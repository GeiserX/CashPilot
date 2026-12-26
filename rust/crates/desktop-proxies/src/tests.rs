//! Tests of the proxies, the import, the copies and their data caps. Only the provider is simulated.
use crate::{
    bindings::*,
    ledger::{Definition, Traffic},
    probe::{CLEANUP, SeenTests, TEST_LIFE},
    tunnel_image,
};
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{
    AppEvent, BoxFuture, DesktopApp, Engines, FakeCatalogProvider, FakeContainerRuntime,
    FakeFirewall, FakeKeychain, FakeLanFence, FakePairingEnroller, FakeSchedulerProvider,
    FakeServiceRegistrar, FakeUpstreamProvider, RecordingEventSink, StartupOptions,
};
use cashpilot_desktop_services::{ServiceManager, ServiceRecord, parse_catalog_docker};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Provider {
    live: Mutex<Vec<LiveCopy>>,
    calls: Mutex<Vec<String>>,
    fail: AtomicBool,
    /// What a failure says instead of its usual text.
    says: Mutex<String>,
    /// The log of the last test, as it was before anything shortened it.
    logged: Mutex<String>,
    /// How long a test of a proxy takes.
    test_takes: Mutex<Duration>,
    /// The engine never answers a deploy.
    hang: AtomicBool,
    /// A failed deploy was refused before anything was created.
    not_created: AtomicBool,
    /// The engine never answers a stop or a removal.
    stop_hangs: AtomicBool,
    status_hangs: AtomicBool,
    status_fails: AtomicBool,
    /// Only a look at the copies fails, and no listing with counters.
    look_fails: AtomicBool,
    /// How long a listing is on its way, and a deploy.
    status_takes: Mutex<Duration>,
    deploy_takes: Mutex<Duration>,
    /// How long the answer to a start is on its way, and one's own IP.
    start_takes: Mutex<Duration>,
    /// The engine never answers a start, and starts nothing.
    start_hangs: AtomicBool,
    start_hangs_for: Mutex<Option<i64>>,
    own_takes: Mutex<Duration>,
    stop_takes: Mutex<Duration>,
    /// The copies whose stop takes another time than that.
    stop_slow: Mutex<BTreeMap<(i64, &'static str), Duration>>,
    /// The copies whose stop only fails, by proxy and slug, and after how long.
    stop_fails: Mutex<BTreeMap<(i64, &'static str), Duration>>,
    /// Each deploy, stop and start by the app with its proxy, its service and when it came.
    order: Mutex<Vec<(&'static str, i64, String, tokio::time::Instant)>>,
    /// The services with something that an earlier deploy left behind.
    left: Mutex<Vec<(String, i64)>>,
    repair_fails: Mutex<Option<String>>,
    /// The use right before a stop, and an engine that does not say it.
    last: Mutex<Option<u64>>,
    last_hangs: AtomicBool,
    /// This engine is known to have no counters.
    mute: AtomicBool,
    /// This computer's own address is not known.
    no_own: AtomicBool,
    sweeps: AtomicUsize,
    sweep: Mutex<Sweep>,
}
#[derive(Clone, Copy, Default)]
enum Sweep {
    #[default]
    Stays,
    Hangs,
    /// Nothing failed, but a tunnel is still watched.
    Waits,
    /// The engine could not be asked.
    Unchecked,
    Clean,
}
thread_local! {
    static NOW: std::cell::Cell<i64> = const { std::cell::Cell::new(1_704_067_200) };
}
fn answer<'a, T: Send + 'a>(v: T) -> BoxFuture<'a, T> {
    Box::pin(async move { v })
}
impl Provider {
    fn exit(&self, d: &Definition) -> Result<ProxyTestResult, ProxyError> {
        if self.fail.load(SeqCst) {
            let says = self.says.lock().unwrap().clone();
            if !says.is_empty() {
                return Err(ProxyError::Failed(says));
            }
            return Err(ProxyError::Failed(format!(
                "refused {} {}",
                d.password, d.username
            )));
        }
        Ok(ProxyTestResult {
            exit_ip: "203.0.113.9".into(),
            country: "DE".into(),
            ms: 123,
        })
    }
    /// The tunnel that Docker has for the copy.
    fn tunnel(&self) -> String {
        let live = self.live.lock().unwrap();
        live.first()
            .map_or("t1".into(), |c| c.traffic.tunnel_id.clone())
    }
    /// A stop or a removal that fails, after the time that it takes.
    fn fails_later<T>(&self) -> Operation<'_, T> {
        let (takes, says) = (*self.stop_takes.lock().unwrap(), self.said("busy"));
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            Err(ProxyError::Failed(says))
        })
    }
    /// It stops a tunnel that ran.
    fn count(&self, counted: Counted<'_>) {
        if let Some(rx) = *self.last.lock().unwrap() {
            let t = &mut self.live.lock().unwrap()[0].traffic;
            t.rx = Some(rx);
            counted(t.clone())
        }
    }
    /// What a failure says.
    fn said(&self, usual: &str) -> String {
        let says = self.says.lock().unwrap().clone();
        if says.is_empty() { usual.into() } else { says }
    }
    fn note(&self, s: &str) {
        self.calls.lock().unwrap().push(s.into())
    }
    fn came(&self, what: &'static str, req: &Copy<'_>) {
        let slug = req.held.slug().to_owned();
        let now = tokio::time::Instant::now();
        self.order.lock().unwrap().push((what, req.id, slug, now));
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}
impl ProxyProvider for Provider {
    fn own_ip(&self) -> BoxFuture<'_, String> {
        let takes = *self.own_takes.lock().unwrap();
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            if self.no_own.load(SeqCst) {
                return "192.168.1.7".into();
            }
            "203.0.113.9".into()
        })
    }
    fn probe(&self) -> &dyn crate::probe::ProbeHost {
        panic!("test provider overrides the probe")
    }
    fn test_proxy<'a>(
        &'a self,
        d: &'a Definition,
        own: &'a str,
        clean: crate::probe::Clean<'a>,
    ) -> Operation<'a, ProxyTestResult> {
        *self.logged.lock().unwrap() = clean(&self.said("up"));
        assert_eq!(own, "203.0.113.9");
        self.note("test");
        let (takes, exit) = (*self.test_takes.lock().unwrap(), self.exit(d));
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            exit
        })
    }
    fn deploy<'a>(&'a self, req: Deploy<'a>) -> Operation<'a, (ProxyTestResult, String)> {
        assert!(["sample", "zeta"].contains(&req.start.copy.held.slug()));
        assert_eq!(req.acknowledged, ["account_risk"]);
        // The service itself has the image of the catalog.
        let image = ["example/image:2", "example/image:1"][usize::from(req.routed)];
        assert_eq!(req.service.docker.image, image);
        if req.routed {
            let given = req.credentials.get("EMAIL").cloned().unwrap_or_default();
            self.note(&format!("routed {given}"));
        }
        self.note("deploy");
        self.came("deploy", &req.start.copy);
        if self.hang.load(SeqCst) {
            return Box::pin(std::future::pending());
        }
        let not_created = self.not_created.load(SeqCst);
        let exit = self.exit(req.start.definition).map_err(|e| match e {
            ProxyError::Failed(e) if not_created => ProxyError::NotCreated(e),
            e => e,
        });
        let takes = *self.deploy_takes.lock().unwrap();
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            exit.map(|exit| (exit, self.tunnel()))
        })
    }
    fn sweep_tests<'a>(&'a self, seen: &'a mut SeenTests) -> Operation<'a, bool> {
        self.sweeps.fetch_add(1, SeqCst);
        seen.clear();
        match *self.sweep.lock().unwrap() {
            Sweep::Stays => answer(Err(ProxyError::Failed(self.said("a test tunnel stays")))),
            Sweep::Hangs => Box::pin(std::future::pending()),
            Sweep::Waits => {
                seen.insert("a1".into(), tokio::time::Instant::now());
                answer(Ok(true))
            }
            Sweep::Unchecked => answer(Ok(false)),
            Sweep::Clean => answer(Ok(true)),
        }
    }
    fn leftovers(&self) -> Operation<'_, Vec<(String, i64)>> {
        answer(Ok(self.left.lock().unwrap().clone()))
    }
    fn clear<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, ()> {
        self.note(&format!("clear {}", copy.held.slug()));
        answer(Ok(()))
    }
    fn no_counters(&self) -> bool {
        self.mute.load(SeqCst)
    }
    /// What the listing has, or more: the copy went on since then.
    fn traffic<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, Traffic> {
        if self.last_hangs.load(SeqCst) {
            return Box::pin(std::future::pending());
        }
        let mut live = self.live.lock().unwrap();
        let mine = |c: &&mut LiveCopy| c.id == copy.id && c.slug == copy.held.slug();
        let mut mine = live.iter_mut().filter(mine);
        let mine = mine.find(|c| c.tunnel_status == "running");
        let t = mine.map(|c| {
            if let Some(rx) = *self.last.lock().unwrap() {
                c.traffic.rx = c.traffic.rx.map(|_| rx)
            }
            c.traffic.clone()
        });
        answer(Ok(t.unwrap_or_default()))
    }
    fn repair<'a>(&'a self, copy: Copy<'a>, down: bool, counted: Counted<'a>) -> Operation<'a, ()> {
        self.count(counted);
        let what = if down { "down" } else { "repair" };
        self.note(&format!("{what} {} {}", copy.id, copy.held.slug()));
        answer(match &*self.repair_fails.lock().unwrap() {
            Some(e) => Err(ProxyError::Failed(e.clone())),
            None => Ok(()),
        })
    }
    fn start<'a>(&'a self, req: Start<'a>) -> Operation<'a, String> {
        assert!(["sample", "zeta"].contains(&req.copy.held.slug()));
        assert_eq!(req.own_ip, "203.0.113.9");
        self.note(if req.unless_tripped { "auto" } else { "start" });
        if req.unless_tripped {
            self.came("auto", &req.copy);
        }
        if self.fail.load(SeqCst) {
            return answer(Err(ProxyError::Tripped(self.said("trip"))));
        }
        let for_one = *self.start_hangs_for.lock().unwrap() == Some(req.copy.id);
        if for_one || self.start_hangs.load(SeqCst) {
            return Box::pin(std::future::pending());
        }
        let pair = (req.copy.id, req.copy.held.slug());
        self.count(req.counted);
        let mut live = self.live.lock().unwrap();
        for c in live.iter_mut().filter(|c| (c.id, &*c.slug) == pair) {
            c.status = "running".into();
            c.tunnel_status = "running".into();
            c.tripped = false
        }
        drop(live);
        let (takes, tunnel) = (*self.start_takes.lock().unwrap(), self.tunnel());
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            Ok(tunnel)
        })
    }
    fn stop<'a>(&'a self, req: Copy<'a>) -> Operation<'a, bool> {
        let slug = req.held.slug();
        self.note("stop");
        self.came("stop", &req);
        let mut fails = self.stop_fails.lock().unwrap().clone().into_iter();
        if let Some((_, after)) = fails.find(|((id, s), _)| (*id, *s) == (req.id, slug)) {
            return Box::pin(async move {
                tokio::time::sleep(after).await;
                Err(ProxyError::Failed("busy".into()))
            });
        }
        if self.stop_hangs.load(SeqCst) {
            return Box::pin(std::future::pending());
        }
        if self.fail.load(SeqCst) {
            return self.fails_later();
        }
        let mut ran = false;
        let mut live = self.live.lock().unwrap();
        for c in live
            .iter_mut()
            .filter(|c| (c.id, &*c.slug) == (req.id, slug))
        {
            ran |= [&c.status, &c.tunnel_status]
                .iter()
                .any(|s| matches!(s.as_str(), "running" | "paused"));
            c.status = "exited".into();
            c.tunnel_status = "exited".into()
        }
        let mut slow = self.stop_slow.lock().unwrap().clone().into_iter();
        let slow = slow.find(|((id, s), _)| (*id, *s) == (req.id, slug));
        let takes = slow.map_or(*self.stop_takes.lock().unwrap(), |x| x.1);
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            Ok(ran)
        })
    }
    fn remove<'a>(&'a self, req: Copy<'a>) -> Operation<'a, ()> {
        assert!(["sample", "zeta"].contains(&req.held.slug()));
        self.note("remove");
        if self.stop_hangs.load(SeqCst) {
            // Docker does it all the same.
            self.live.lock().unwrap().clear();
            return Box::pin(std::future::pending());
        }
        if self.fail.load(SeqCst) {
            return self.fails_later();
        }
        let pair = (req.id, req.held.slug());
        let mut live = self.live.lock().unwrap();
        live.retain(|c| (c.id, &*c.slug) != pair);
        answer(Ok(()))
    }
    fn status(&self, counters: bool) -> Operation<'_, Vec<LiveCopy>> {
        self.note(if counters { "tick" } else { "reread" });
        if self.status_hangs.load(SeqCst) {
            return Box::pin(std::future::pending());
        }
        if self.status_fails.load(SeqCst) {
            return answer(Err(ProxyError::Failed("no listing".into())));
        }
        if !counters && self.look_fails.load(SeqCst) {
            return answer(Err(ProxyError::Failed(self.said("no listing"))));
        }
        let (mut live, takes) = (
            self.live.lock().unwrap().clone(),
            *self.status_takes.lock().unwrap(),
        );
        if self.last.lock().unwrap().is_some() {
            // Docker has no numbers of a tunnel that is down.
            let down = live.iter_mut().filter(|c| c.tunnel_status != "running");
            down.for_each(|c| (c.traffic.rx, c.traffic.tx) = (None, None))
        }
        Box::pin(async move {
            tokio::time::sleep(takes).await;
            Ok(live)
        })
    }
}

struct Harness {
    _temp: tempfile::TempDir,
    b: ProxyBindings,
    p: Arc<Provider>,
    sink: Arc<RecordingEventSink>,
}
fn service() -> ServiceRecord {
    let raw = json!({"docker":{"image":"example/image:1"},"requirements":{"proxy_risk":{},"devices_per_ip":1}});
    ServiceRecord {
        slug: "sample".into(),
        name: "Alpha".into(),
        category: String::new(),
        status: "live".into(),
        description: String::new(),
        short_description: String::new(),
        custom: false,
        docker: parse_catalog_docker(&raw),
        raw,
    }
}
fn fixture() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let sink = Arc::new(RecordingEventSink::new());
    let app = Arc::new(DesktopApp::new(engines, sink.clone()));
    app.startup(StartupOptions::new(dir.path())).unwrap();
    let catalog = Catalog::load_entries([], None).unwrap();
    let services = ServiceManager::new(app.clone(), Arc::new(catalog));
    services.catalog_provider().set_custom(vec![service()]);
    let p = Arc::new(Provider::default());
    let mut b = ProxyBindings::new(app, &services, Some(p.clone()));
    b.now = || NOW.get();
    NOW.set(1_704_067_200);
    b.app.with_store_mut(|s|s.write(|tx|{
        tx.execute("INSERT INTO deployments(slug,container_id,name,image,status,runtime,custom_image,created_at,updated_at) VALUES ('sample','','','','running','existing-docker','example/image:2','','')",[])?;
        Ok(())
    })).unwrap().unwrap();
    Harness {
        _temp: dir,
        b,
        p,
        sink,
    }
}

fn values() -> Values {
    let user = format!("row-{}", std::process::id());
    let pass = format!("{user}-{}", user.len());
    [
        ("name", "Work"),
        ("kind", "http"),
        ("host", "example.net"),
        ("port", "8080"),
        ("username", &user),
        ("password", &pass),
        ("reset_day", "7"),
        ("cap_gb", "0.001"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.to_string()))
    .collect()
}

async fn deployed() -> Harness {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
        .await
        .unwrap();
    h.p.live.lock().unwrap().push(LiveCopy {
        id: 1,
        slug: "sample".into(),
        status: "running".into(),
        tunnel_status: "running".into(),
        app_starts: true,
        counters: Counters::Read,
        traffic: Traffic {
            tunnel_id: "t1".into(),
            rx: Some(1),
            tx: Some(0),
            exit_ip: "203.0.113.9".into(),
            exit_country: "DE".into(),
            ..Default::default()
        },
        ..Default::default()
    });
    h.p.calls.lock().unwrap().clear();
    h
}

#[tokio::test]
async fn s32_the_state_lists_candidates_and_scored_copies() {
    let mut h = deployed().await;
    h.b.exit_scorer = Some(Arc::new(|ips| {
        assert_eq!(ips, ["203.0.113.9"]);
        [(ips[0].clone(), json!({"score":63}))].into()
    }));
    h.b.tick_once().await;
    let v = serde_json::to_value(h.b.get_proxies_state().unwrap()).unwrap();
    assert_eq!(
        v["candidates"],
        json!([{"slug":"sample","name":"Alpha","refusal":"","needs":["account_risk"],"udp":false}])
    );
    assert_eq!(
        v["proxies"][0]["copies"],
        json!([{"slug":"sample","name":"Alpha","status":"running","tunnelStatus":"running","exitIp":"203.0.113.9","exitCountry":"DE","stoppedByCap":false,"stoppedReason":"","tripped":false,"reduced":[],"exitScore":{"score":63}}])
    );
    assert_eq!(v["proxies"][0]["lastExitScore"], json!({"score":63}));
    assert!(tunnel_image("example/image:latest").is_err());
    assert_eq!(tunnel_image("example/image:2").unwrap(), "example/image:2");
    assert!(tunnel_image("").unwrap().contains("@sha256:"));
}

#[tokio::test]
async fn s33_a_save_encrypts_keeps_clears_and_retargets_the_login() {
    let h = fixture();
    let v = values();
    let created = h.b.save_proxy(0, &v).await.unwrap();
    assert_eq!(created.cap.period_start, "2024-01-01");
    let view = serde_json::to_value(created).unwrap();
    assert_eq!(
        view["secrets"],
        json!({"username":true,"password":true,"auth_key":false})
    );
    let stored =
        h.b.app
            .with_store(|s| {
                s.connection()
                    .query_row("SELECT value FROM proxies", [], |r| r.get::<_, String>(0))
            })
            .unwrap()
            .unwrap();
    for field in ["username", "password"] {
        assert!(!stored.contains(&v[field]));
        assert!(!view.to_string().contains(&v[field]));
    }
    assert!(
        h.b.save_proxy(1, &[("host".into(), "other.net".into())].into())
            .await
            .is_err()
    );
    let edit =
        h.b.save_proxy(
            1,
            &[
                ("username".into(), String::new()),
                ("clear_password".into(), "true".into()),
            ]
            .into(),
        )
        .await
        .unwrap();
    assert!(edit.secrets["username"] && !edit.secrets["password"]);
}

#[test]
fn s34_a_preview_saves_nothing_and_blanks_refused_lines() {
    let h = fixture();
    let v = values();
    let text = format!(
        "# ignore\r\n\u{feff}socks5h://{}:{}@Example.net:80/\nexample.net:80:{}:{}\u{2028}a.net:23:b.net:80\nhttps://unused:1",
        v["username"], v["password"], v["username"], v["password"]
    );
    let out = serde_json::to_value(h.b.check_proxy_list(&text, &Values::new()).unwrap()).unwrap();
    assert_eq!(
        out["counts"],
        json!({"ok":1,"duplicate":1,"error":2,"added":0})
    );
    assert_eq!(
        out["lines"][0],
        json!({"line":2,"kind":"socks5","host":"Example.net","port":80,"hasUser":true,"hasPassword":true,"ok":true,"error":"","duplicateOfLine":0,"duplicateOfProxy":0})
    );
    assert_eq!(out["lines"][1]["duplicateOfLine"], 2);
    assert_eq!(out["lines"][2]["host"], "");
    assert!(!out.to_string().contains(&v["username"]));
    assert!(h.b.get_proxies_state().unwrap().proxies.is_empty());
    assert!(
        h.b.check_proxy_list(&"a.net:80\n".repeat(501), &Values::new())
            .is_err()
    );
}

#[test]
fn s35_an_add_rechecks_duplicates_and_rolls_back_the_whole_batch() {
    let h = fixture();
    let text = "a.net, 80\nb.net 8080";
    let opts = [("name_prefix".into(), "Pool".into())].into();
    h.b.app.with_store(|s|s.connection().execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON proxies WHEN (SELECT count(*) FROM proxies)=1 BEGIN SELECT RAISE(ABORT,'blocked'); END;")).unwrap().unwrap();
    assert!(h.b.add_proxy_list(text, &opts).is_err());
    assert!(h.b.get_proxies_state().unwrap().proxies.is_empty());
    h.b.app
        .with_store(|s| s.connection().execute_batch("DROP TRIGGER fail_second"))
        .unwrap()
        .unwrap();
    let out = h.b.add_proxy_list(text, &opts).unwrap();
    assert_eq!(
        serde_json::to_value(out.added).unwrap(),
        json!([{"line":1,"id":1},{"line":2,"id":2}])
    );
    let again =
        h.b.add_proxy_list("http://A.NET:80\nc.net:99", &opts)
            .unwrap();
    assert_eq!(again.lines[0].duplicate_of_proxy, 1);
    assert_eq!(again.counts.added, 1);
    assert_eq!(h.b.get_proxies_state().unwrap().proxies[2].name, "Pool 3");
}

#[tokio::test]
async fn s36_a_proxy_with_recorded_copies_cannot_be_deleted() {
    let h = deployed().await;
    assert!(h.b.delete_proxy(1).is_err());
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    h.b.delete_proxy(1).unwrap();
    assert_eq!(h.b.delete_proxy(1).unwrap_err(), "no such proxy");
}

#[tokio::test]
async fn s37_a_failed_test_hides_the_login_and_keeps_the_last_good_exit() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    let result = h.b.test_proxy(1).await.unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({"exitIp":"203.0.113.9","country":"DE","ms":123})
    );
    h.p.fail.store(true, SeqCst);
    assert_eq!(h.b.test_proxy(1).await.unwrap_err(), "refused *** ***");
    let v = serde_json::to_value(h.b.get_proxies_state().unwrap()).unwrap();
    assert_eq!(v["proxies"][0]["lastExitIp"], "203.0.113.9");
    assert_eq!(
        v["proxies"][0]["lastTest"],
        json!({"ok":false,"at":"2024-01-01T00:00:00Z","error":"refused *** ***"})
    );
}

/// A test that uses all its time still says when its tunnel could not be removed.
#[tokio::test(start_paused = true)]
async fn s37_a_test_that_runs_out_of_time_reports_its_clean_up() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    h.p.fail.store(true, SeqCst);
    *h.p.says.lock().unwrap() = "the tunnel stays".into();
    *h.p.test_takes.lock().unwrap() = TEST_LIFE + CLEANUP;
    assert_eq!(h.b.test_proxy(1).await.unwrap_err(), "the tunnel stays");
}

#[tokio::test]
async fn s38_a_deploy_that_created_nothing_leaves_no_new_record() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    assert!(h.b.deploy_proxied_copy("sample", 1, &[]).await.is_err());
    assert!(h.p.calls().is_empty());
    h.p.fail.store(true, SeqCst);
    h.p.not_created.store(true, SeqCst);
    let ack = ["account_risk".into()];
    let said = h.b.deploy_proxied_copy("sample", 1, &ack).await;
    assert!(said.unwrap_err().contains("nothing of it was created"));
    assert!(h.b.read(|db| db.records(1)).unwrap().is_empty());
    h.p.fail.store(false, SeqCst);
    let result = h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
    assert!(result.warning.contains("203.0.113.9"));
    assert_eq!(h.p.calls(), ["deploy", "deploy", "tick"]);
    h.p.fail.store(true, SeqCst);
    assert!(h.b.deploy_proxied_copy("sample", 1, &ack).await.is_err());
    assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
}

#[tokio::test]
async fn s39_the_owner_mark_comes_before_the_stop_and_blocks_recovery() {
    let h = deployed().await;
    h.p.fail.store(true, SeqCst);
    assert!(h.b.stop_proxied_copy("sample", 1).await.is_err());
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].owner);
    h.p.fail.store(false, SeqCst);
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    assert_eq!(h.p.calls(), ["stop", "stop", "tick"]);
}

#[tokio::test]
async fn s40_a_start_by_the_owner_clears_a_trip_only_when_it_worked() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].tripped = true;
    h.b.tick_once().await;
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].tripped);
    h.p.fail.store(true, SeqCst);
    assert!(h.b.start_proxied_copy("sample", 1).await.is_err());
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].tripped);
    h.p.fail.store(false, SeqCst);
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert!(!h.b.read(|db| db.records(1)).unwrap()[0].tripped);
    assert_eq!(h.p.calls(), ["tick", "reread", "start", "start", "tick"]);
}

#[tokio::test]
async fn s41_a_failed_removal_keeps_the_record() {
    let h = deployed().await;
    h.p.fail.store(true, SeqCst);
    assert!(h.b.remove_proxied_copy("sample", 1).await.is_err());
    assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
    h.p.fail.store(false, SeqCst);
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    assert!(h.b.read(|db| db.records(1)).unwrap().is_empty());
    assert_eq!(h.p.calls(), ["remove", "remove", "tick"]);
}

#[tokio::test]
async fn s42_a_reset_releases_the_cap_once_and_keeps_the_baseline() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    h.b.tick_once().await;
    assert!(h.b.start_proxied_copy("sample", 1).await.is_err());
    assert_eq!(h.b.reset_proxy_usage(1).await.unwrap(), ["sample"]);
    assert_eq!(
        h.b.get_proxies_state().unwrap().proxies[0].cap.used_bytes,
        0
    );
    assert_eq!(
        serde_json::to_value(h.b.reset_proxy_usage(1).await.unwrap()).unwrap(),
        json!([])
    );
}

#[tokio::test(start_paused = true)]
async fn s43_the_ticker_recovers_a_copy_and_tells_a_cap_once() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].tunnel_status = "exited".into();
    let b = Arc::new(h.b);
    let cancel = CancellationToken::new();
    let job = tokio::spawn({
        let b = b.clone();
        let c = cancel.clone();
        async move { b.run_ticker(c).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(h.p.calls(), ["tick", "reread", "auto"]);
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(b.proxy_notifications().is_empty());
    for seconds in [1, 60] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    job.await.unwrap();
    assert_eq!(
        h.p.calls(),
        ["tick", "reread", "auto", "tick", "stop", "tick"]
    );
    // Old test tunnels are looked for every minute, and one that stays is said once.
    assert_eq!(h.p.sweeps.load(SeqCst), 3);
    let said = |e: &AppEvent| matches!(e, AppEvent::Error { scope, .. } if scope == "proxy-test");
    assert_eq!(h.sink.events().iter().filter(|e| said(e)).count(), 1);
    let notices = b.proxy_notifications();
    assert_eq!(notices.len(), 1);
    assert!(
        notices[0]
            .message
            .starts_with("Stopped: Work reached 90% of its 0.001 GB cap")
    );
    assert_eq!(
        h.sink
            .events()
            .iter()
            .filter(|e| matches!(e,AppEvent::Notice{scope,..} if scope=="proxy-cap"))
            .count(),
        1
    );
}

#[tokio::test]
async fn s38_needs_required_fields_and_udp_are_checked_before_a_deploy() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    let mut s = service();
    s.docker.cap_add = vec!["CAP_NET_ADMIN".into(), "net_raw".into()];
    s.docker.devices = vec!["/dev/net/tun:/dev/net/tun:rwm".into()];
    s.docker.udp_port_range = Some(Default::default());
    s.raw["docker"]["env"] =
        json!([{"key":"PORTS","label":"Range","port_range":true,"required":true}]);
    h.b.catalog.set_custom(vec![s.clone()]);
    let row = h.b.get_proxies_state().unwrap().candidates.remove(0);
    assert!(row.udp);
    assert_eq!(
        row.needs,
        [
            "net_admin",
            "net_raw",
            "tun_device",
            "no_inbound",
            "account_risk"
        ]
    );
    assert!(
        h.b.deploy_proxied_copy("sample", 1, &row.needs)
            .await
            .unwrap_err()
            .contains("Range")
    );
    s.raw["docker"]["env"] = json!([]);
    h.b.catalog.set_custom(vec![s.clone()]);
    assert!(
        h.b.deploy_proxied_copy("sample", 1, &row.needs)
            .await
            .unwrap_err()
            .contains("Tailscale")
    );
    s.docker.cap_add.push("SYS_ADMIN".into());
    h.b.catalog.set_custom(vec![s]);
    assert!(
        h.b.get_proxies_state().unwrap().candidates[0]
            .refusal
            .contains("SYS_ADMIN")
    );
    assert!(h.p.calls().is_empty());
}

#[tokio::test]
async fn s43_a_busy_stop_is_retried_and_a_trip_blocks_an_automatic_start() {
    let h = deployed().await;
    let hold = h.b.slugs.try_lock("sample").unwrap();
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_001);
    h.b.tick_once().await;
    assert!(
        h.b.proxy_notifications()[0]
            .message
            .contains("another change of the service is running")
    );
    drop(hold);
    h.b.tick_once().await;
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].capped);
    h.p.fail.store(true, SeqCst);
    assert!(h.b.reset_proxy_usage(1).await.unwrap().is_empty());
    let rows = h.b.read(|db| db.records(1)).unwrap();
    assert!(rows[0].tripped && !rows[0].capped);
    h.b.tick_once().await;
    assert_eq!(h.p.calls().iter().filter(|s| *s == "auto").count(), 1);
}

/// Docker can still finish a deploy that failed or ran out of time, so its pair keeps a
/// record: it is shown, and its proxy cannot be deleted under it.
#[tokio::test(start_paused = true)]
async fn s38_a_deploy_with_an_unclear_end_keeps_its_record() {
    let ack = ["account_risk".into()];
    for hang in [true, false] {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        h.p.hang.store(hang, SeqCst);
        h.p.fail.store(!hang, SeqCst);
        h.b.deploy_proxied_copy("sample", 1, &ack)
            .await
            .unwrap_err();
        assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1, "{hang}");
        assert!(h.b.delete_proxy(1).is_err(), "{hang}");
        // A later attempt that creates nothing says nothing about the earlier one.
        h.p.hang.store(false, SeqCst);
        h.p.fail.store(true, SeqCst);
        h.p.not_created.store(true, SeqCst);
        h.b.deploy_proxied_copy("sample", 1, &ack)
            .await
            .unwrap_err();
        assert!(h.b.delete_proxy(1).is_err(), "{hang}");
        // Removing the copy, which asks Docker, is what clears it.
        h.p.fail.store(false, SeqCst);
        h.b.remove_proxied_copy("sample", 1).await.unwrap();
        h.b.delete_proxy(1).unwrap();
    }
}

/// Until the new pair runs, the record says what is true of the old one: who stopped it
/// and what its owner agreed to. So nothing starts a pair its owner stopped.
#[tokio::test(start_paused = true)]
async fn s38_a_redeploy_that_does_not_finish_leaves_the_record_as_it_was() {
    let ack = ["account_risk".to_owned()];
    let row = |h: &Harness| {
        let r = h.b.read(|db| db.records(1)).unwrap().remove(0);
        (r.owner, r.tripped, r.capped, r.acknowledged)
    };
    // The app ends in the middle, the deadline passes, the engine refuses.
    for end in ["crash", "deadline", "refusal"] {
        let h = deployed().await;
        h.b.app
            .with_store(|s| {
                s.connection().execute(
                    "UPDATE proxied_copies SET stopped_by_owner=1,tripped=1,stopped_by_cap=1,acknowledged='net_raw'",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let before = (true, true, true, vec!["net_raw".to_owned()]);
        for c in h.p.live.lock().unwrap().iter_mut() {
            c.status = "exited".into();
            c.tunnel_status = "exited".into();
        }
        h.p.hang.store(end != "refusal", SeqCst);
        h.p.fail.store(end == "refusal", SeqCst);
        let deploy = h.b.deploy_proxied_copy("sample", 1, &ack);
        if end == "crash" {
            assert!(
                tokio::time::timeout(Duration::from_secs(1), deploy)
                    .await
                    .is_err()
            );
        } else {
            deploy.await.unwrap_err();
        }
        assert_eq!(h.p.calls(), ["deploy"], "{end}");
        assert_eq!(row(&h), before, "{end}");
        h.p.fail.store(false, SeqCst);
        h.b.tick_once().await;
        assert!(!h.p.calls().contains(&"auto".to_owned()), "{end}");

        h.p.hang.store(false, SeqCst);
        h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
        assert_eq!(row(&h), (false, false, false, ack.to_vec()), "{end}");
    }
}

/// Whatever form a provider's error gives the login, and wherever the length limit falls,
/// neither the answer, the database nor a Debug text has it.
#[tokio::test]
async fn a_provider_error_never_carries_the_login() {
    let h = fixture();
    let mut v = values();
    v.insert("username".into(), "north wind".into());
    v.insert("password".into(), "blue sky+tea".into());
    h.b.save_proxy(0, &v).await.unwrap();
    h.p.fail.store(true, SeqCst);
    let clean = |text: &str, at: &str| {
        for word in ["north", "wind", "blue", "sky", "tea"] {
            assert!(!text.contains(word), "{at}: {text}");
        }
    };
    for login in [
        "north+wind:blue+sky%2btea",
        "north%20wind:blue%20sky%2Btea",
        "north wind:blue sky+tea",
    ] {
        for pad in (340..400).step_by(3) {
            let text = format!("{} http://{login}@proxy.example", "x".repeat(pad));
            let debug = format!("{:?}", ProxyError::Failed(text.clone()));
            clean(&debug, "debug");
            *h.p.says.lock().unwrap() = text;
            clean(&h.b.test_proxy(1).await.unwrap_err(), "answer");
        }
        let ack = ["account_risk".into()];
        clean(
            &h.b.deploy_proxied_copy("sample", 1, &ack)
                .await
                .unwrap_err(),
            "deploy",
        );
        let stored =
            h.b.app
                .with_store(|s| {
                    s.connection().query_row(
                        "SELECT (SELECT state FROM proxies)||(SELECT group_concat(detail) FROM runtime_events)",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                })
                .unwrap()
                .unwrap();
        assert!(stored.contains("xxx"));
        clean(&stored, "database");
    }
}

fn edit(pairs: &[(&str, &str)]) -> Values {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Another server, with the login typed again.
fn other_server() -> Values {
    let mut v = values();
    v.insert("host".into(), "new.example.net".into());
    v
}

/// Whether the proxy shows a test, and the exit it shows.
fn shown(h: &Harness) -> (Option<bool>, String) {
    let v = h.b.get_proxies_state().unwrap().proxies.remove(0);
    assert_eq!(v.last_country.is_empty(), v.last_exit_ip.is_empty());
    assert_eq!(v.last_checked_at.is_empty(), v.last_exit_ip.is_empty());
    (v.last_test.map(|t| t.ok), v.last_exit_ip)
}

/// A test that ends after its proxy was pointed at another server says so, and neither
/// its exit nor its verdict is shown for the new one.
#[tokio::test(start_paused = true)]
async fn s37_a_test_of_the_connection_before_an_edit_is_not_shown() {
    for fails in [false, true] {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        *h.p.test_takes.lock().unwrap() = Duration::from_secs(30);
        h.p.fail.store(fails, SeqCst);
        *h.p.says.lock().unwrap() = "the tunnel stays".into();
        let new = other_server();
        let (tested, saved) = tokio::join!(h.b.test_proxy(1), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(h.p.calls(), ["test"]);
            h.b.save_proxy(1, &new).await
        });
        assert_eq!(saved.unwrap().host, "new.example.net");
        assert_eq!(shown(&h), (None, String::new()), "{fails}");
        let said = tested.unwrap_err();
        assert!(said.contains("changed during the test"), "{said}");
        // Why it failed can name the login from before the edit.
        assert_eq!(said.contains("Message hidden"), fails, "{said}");
    }
}

/// An edit of the connection drops what was learned about the one before it. A new name,
/// cap or rotation keeps it, also when the edit comes during the test.
#[tokio::test(start_paused = true)]
async fn s37_only_an_edit_of_the_connection_drops_a_result() {
    let good = (Some(true), "203.0.113.9".to_owned());
    let none = (None, String::new());
    let other = [
        edit(&[("name", "Home")]),
        edit(&[("cap_gb", "5"), ("cap_threshold_pct", "50")]),
        edit(&[("reset_day", "9")]),
        edit(&[("rotating", "true")]),
    ];
    let connection = [
        other_server(),
        edit(&[("kind", "socks5")]),
        edit(&[("username", "someone")]),
        edit(&[("password", "something")]),
        edit(&[("clear_password", "true")]),
    ];
    let cases = other
        .iter()
        .map(|e| (e, &good))
        .chain(connection.iter().map(|e| (e, &none)));
    for (i, (values_now, want)) in cases.enumerate() {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        h.b.test_proxy(1).await.unwrap();
        assert_eq!(shown(&h), good);
        h.b.save_proxy(1, values_now).await.unwrap();
        assert_eq!(&shown(&h), want, "{i}");
        // The connection as it is now can be tested again.
        h.b.test_proxy(1).await.unwrap();
        assert_eq!(shown(&h), good, "{i}");
    }
    for e in &other {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        *h.p.test_takes.lock().unwrap() = Duration::from_secs(30);
        let (tested, saved) = tokio::join!(h.b.test_proxy(1), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.b.save_proxy(1, e).await
        });
        saved.unwrap();
        tested.unwrap();
        assert_eq!(shown(&h), good);
    }
}

/// A copy keeps the connection that its tunnel started with, whatever its timing data says
/// and also when nothing was read of it before the edit. Only a start or a deploy that
/// succeeded makes its exit the proxy's again. Its bytes always count.
#[tokio::test]
async fn s43_a_tunnel_from_before_an_edit_gives_the_proxy_no_exit() {
    for sampled in [true, false] {
        let h = deployed().await;
        let traffic = |rx: Option<u64>, at: &str| {
            let t = &mut h.p.live.lock().unwrap()[0].traffic;
            (t.rx, t.started_at) = (rx, at.into());
        };
        traffic(sampled.then_some(1), "2024-01-01T00:00:00Z");
        h.b.tick_once().await;
        assert_eq!(shown(&h).1.is_empty(), !sampled);
        h.b.save_proxy(1, &other_server()).await.unwrap();
        // The same run, one whose start is not known, and one that something else started.
        for (i, at) in [
            "2024-01-01T00:00:00Z",
            "",
            "2024-01-01T00:00:00Z",
            "2024-01-01T01:00:00Z",
        ]
        .into_iter()
        .enumerate()
        {
            traffic(Some(100 + i as u64), at);
            h.b.tick_once().await;
            assert_eq!(shown(&h).1, "", "{sampled} {i}");
        }
        assert!(h.b.get_proxies_state().unwrap().proxies[0].cap.used_bytes >= 100);
        h.p.fail.store(true, SeqCst);
        h.b.start_proxied_copy("sample", 1).await.unwrap_err();
        h.b.tick_once().await;
        assert_eq!(shown(&h).1, "");
        h.p.fail.store(false, SeqCst);
        h.b.start_proxied_copy("sample", 1).await.unwrap();
        assert_eq!(shown(&h).1, "203.0.113.9", "{sampled}");
    }
}

/// An edit can come while a deploy hands the earlier connection to the tunnel, and a start
/// with the new one can end while a listing of the earlier tunnel is on its way.
#[tokio::test(start_paused = true)]
async fn s43_an_exit_read_across_a_change_is_not_shown() {
    let h = deployed().await;
    let new = other_server();
    let wait = |secs| tokio::time::sleep(Duration::from_secs(secs));
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(10);
    let ack = ["account_risk".into()];
    let (deploy, ()) = tokio::join!(h.b.deploy_proxied_copy("sample", 1, &ack), async {
        wait(1).await;
        h.b.save_proxy(1, &new).await.unwrap();
    });
    deploy.unwrap();
    assert_eq!(shown(&h).1, "");

    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    let ((), start, ()) = tokio::join!(
        h.b.tick_once(),
        async {
            wait(1).await;
            h.p.live.lock().unwrap()[0].traffic.exit_ip = "203.0.113.77".into();
            h.b.start_proxied_copy("sample", 1).await
        },
        async {
            wait(15).await;
            assert_eq!(shown(&h).1, "");
        }
    );
    start.unwrap();
    assert_eq!(shown(&h).1, "203.0.113.77");
}

/// A redeploy that was refused before it changed anything leaves the exit to the proxy.
/// After any other failure nobody knows which tunnel the copy has.
#[tokio::test]
async fn s38_a_refused_redeploy_keeps_what_the_copy_runs_with() {
    let h = deployed().await;
    h.p.fail.store(true, SeqCst);
    for (not_created, want) in [(true, "203.0.113.77"), (false, "")] {
        h.p.not_created.store(not_created, SeqCst);
        let ip = if not_created { want } else { "203.0.113.78" };
        h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
            .await
            .unwrap_err();
        h.p.live.lock().unwrap()[0].traffic.exit_ip = ip.into();
        h.b.tick_once().await;
        assert_eq!(shown(&h).1, want, "{not_created}");
    }
}

fn copy_exit(h: &Harness) -> String {
    let v = h.b.get_proxies_state().unwrap().proxies.remove(0);
    let c = &v.copies[0];
    assert_eq!(c.exit_country.is_empty(), c.exit_ip.is_empty());
    c.exit_ip.clone()
}

/// The exit of a tunnel that is not the installed one, such as the earlier pair on another
/// engine, is neither the copy's nor the proxy's. Its bytes count.
#[tokio::test]
async fn s43_the_exit_of_another_tunnel_is_never_shown() {
    let h = deployed().await;
    let tunnel = |id: &str, ip: &str, rx| {
        let t = &mut h.p.live.lock().unwrap()[0].traffic;
        (t.tunnel_id, t.exit_ip, t.rx) = (id.into(), ip.into(), Some(rx));
    };
    h.b.tick_once().await;
    assert_eq!(copy_exit(&h), "203.0.113.9");
    h.b.save_proxy(1, &other_server()).await.unwrap();
    // The copy still has the earlier connection.
    assert_eq!(copy_exit(&h), "");
    tunnel("t2", "203.0.113.77", 10);
    h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
        .await
        .unwrap();
    assert_eq!(
        (copy_exit(&h), shown(&h).1),
        ("203.0.113.77".into(), "203.0.113.77".into())
    );
    let used = || h.b.get_proxies_state().unwrap().proxies[0].cap.used_bytes;
    let before = used();
    for (i, id) in ["t1", "", "t1"].into_iter().enumerate() {
        tunnel(id, "203.0.113.9", 100 + i as u64);
        h.b.tick_once().await;
        assert_eq!(
            (copy_exit(&h), shown(&h).1),
            (String::new(), "203.0.113.77".into())
        );
    }
    assert!(used() > before);
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    assert!(h.b.read(|db| db.load(1)).unwrap().1.tunnels.is_empty());
}

/// An exit that was stored without saying what it was read for is not shown. A test, or a
/// start of the copy, gives a new one.
#[tokio::test]
async fn s43_a_stored_exit_without_proof_is_not_shown() {
    for test in [true, false] {
        let h = deployed().await;
        h.b.tick_once().await;
        assert_eq!(shown(&h).1, "203.0.113.9");
        h.b.app
            .with_store(|s| {
                s.connection().execute(
                    "UPDATE proxies SET state=json_remove(state,'$.tunnels','$.exit_source')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        h.p.live.lock().unwrap()[0].traffic.exit_ip = "203.0.113.77".into();
        for _ in 0..3 {
            assert_eq!((copy_exit(&h), shown(&h).1), (String::new(), String::new()));
            h.b.tick_once().await;
        }
        if test {
            h.b.test_proxy(1).await.unwrap();
            assert_eq!(shown(&h), (Some(true), "203.0.113.9".into()));
        } else {
            h.b.start_proxied_copy("sample", 1).await.unwrap();
            assert_eq!(shown(&h).1, "203.0.113.77");
        }
    }
}

/// The proxy shows the exit of a tunnel only while a copy runs behind that tunnel. The
/// exit that a test found needs none.
#[tokio::test]
async fn s43_the_exit_of_a_replaced_or_removed_tunnel_is_not_the_proxys() {
    let h = deployed().await;
    h.b.tick_once().await;
    assert_eq!(shown(&h).1, "203.0.113.9");
    let tunnel = |rx| {
        let t = &mut h.p.live.lock().unwrap()[0].traffic;
        (t.tunnel_id, t.exit_ip, t.rx) = ("t2".into(), "203.0.113.77".into(), rx);
    };
    tunnel(None);
    h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
        .await
        .unwrap();
    // Nothing was counted of the new one yet.
    assert_eq!(
        (copy_exit(&h), shown(&h).1),
        ("203.0.113.77".into(), String::new())
    );
    tunnel(Some(5));
    h.b.tick_once().await;
    assert_eq!(shown(&h).1, "203.0.113.77");
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    assert_eq!(shown(&h), (None, String::new()));

    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = None;
    h.b.test_proxy(1).await.unwrap();
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    assert_eq!(shown(&h), (Some(true), "203.0.113.9".into()));
}

/// A removal without an answer leaves the record for another try, but the exit of its
/// tunnel is given up before Docker is asked. What a test found stays.
#[tokio::test(start_paused = true)]
async fn s41_a_removal_gives_up_the_exit_first() {
    for tested in [false, true] {
        let h = deployed().await;
        if tested {
            h.p.live.lock().unwrap()[0].traffic.rx = None;
            h.b.test_proxy(1).await.unwrap();
        } else {
            h.b.tick_once().await;
        }
        assert_eq!(shown(&h).1, "203.0.113.9");
        h.p.stop_hangs.store(true, SeqCst);
        h.b.remove_proxied_copy("sample", 1).await.unwrap_err();
        for _ in 0..2 {
            assert_eq!(shown(&h).1.is_empty(), !tested);
            h.b.tick_once().await;
        }
        assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
        h.p.stop_hangs.store(false, SeqCst);
        h.b.remove_proxied_copy("sample", 1).await.unwrap();
        assert!(h.b.read(|db| db.records(1)).unwrap().is_empty());
    }
    // It cannot be given up, so nothing is removed.
    let h = deployed().await;
    h.b.tick_once().await;
    h.p.calls.lock().unwrap().clear();
    h.sql("CREATE TRIGGER full BEFORE UPDATE ON proxies BEGIN SELECT RAISE(ABORT,'blocked'); END");
    h.b.remove_proxied_copy("sample", 1).await.unwrap_err();
    assert!(h.p.calls().is_empty(), "{:?}", h.p.calls());
    assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
    h.sql("DROP TRIGGER full");
    // One that cannot be read shows nothing, and does not keep its copy.
    h.sql("UPDATE proxies SET state='{'");
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    h.b.delete_proxy(1).unwrap();
}

/// Without Docker nothing is removed, so the tunnel and its exit stay what they were.
#[tokio::test]
async fn s41_a_removal_without_docker_changes_nothing() {
    let mut h = deployed().await;
    h.b.tick_once().await;
    let p = h.b.provider.take();
    h.b.remove_proxied_copy("sample", 1).await.unwrap_err();
    h.b.provider = p;
    h.b.tick_once().await;
    assert_eq!(shown(&h).1, "203.0.113.9");
    assert!(h.up() && !h.p.calls().contains(&"remove".to_owned()));
}

/// The settings are the same again, but the test did not run with what was saved last.
#[tokio::test(start_paused = true)]
async fn s37_a_test_across_an_edit_and_back_is_not_kept() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    *h.p.test_takes.lock().unwrap() = Duration::from_secs(30);
    let (tested, ()) = tokio::join!(h.b.test_proxy(1), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.b.save_proxy(1, &other_server()).await.unwrap();
        h.b.save_proxy(1, &values()).await.unwrap();
    });
    assert!(tested.unwrap_err().contains("changed during the test"));
    assert_eq!(shown(&h), (None, String::new()));
}

fn cap_notice(h: &Harness) -> String {
    let mut all = h.b.proxy_notifications();
    assert_eq!(all.len(), 1);
    all.remove(0).message
}

/// "Stopped" is said only once the stop is confirmed: not while Docker works on it, not
/// after the pass was cut off, and not by an app that has just started.
#[tokio::test(start_paused = true)]
async fn s43_a_stop_that_is_not_confirmed_is_never_called_stopped() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    h.p.stop_hangs.store(true, SeqCst);
    let (cut, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(60), h.b.tick_once()),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(h.p.calls(), ["tick", "stop"]);
            assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
        }
    );
    assert!(cut.is_err());
    let said = cap_notice(&h);
    assert!(
        !said.contains("Stopped") && said.contains("sample"),
        "{said}"
    );

    // Nothing is known after a restart, until Docker lists the copies.
    let services = ServiceManager::new(
        h.b.app.clone(),
        Arc::new(Catalog::load_entries([], None).unwrap()),
    );
    let again = ProxyBindings::new(h.b.app.clone(), &services, Some(h.p.clone()));
    let said = again.proxy_notifications().remove(0).message;
    assert!(!said.contains("Stopped"), "{said}");
    assert!(said.starts_with("Work reached 90% of its 0.001 GB cap"));

    h.p.stop_hangs.store(false, SeqCst);
    h.b.tick_once().await;
    assert!(cap_notice(&h).starts_with("Stopped: Work reached 90%"));
    // Started again behind the app's back, and Docker refuses to stop it.
    h.p.live.lock().unwrap()[0].status = "running".into();
    h.p.fail.store(true, SeqCst);
    h.b.tick_once().await;
    let said = cap_notice(&h);
    assert!(
        !said.contains("Stopped") && said.contains("sample (busy)"),
        "{said}"
    );
}

/// A copy that was stopped or removed another way is no longer said to resist.
#[tokio::test]
async fn s43_a_copy_stopped_or_removed_by_its_owner_is_not_retried() {
    for remove in [false, true] {
        let h = deployed().await;
        let hold = h.b.slugs.try_lock("sample").unwrap();
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
        assert!(cap_notice(&h).contains("another change of the service is running"));
        drop(hold);
        if remove {
            h.b.remove_proxied_copy("sample", 1).await.unwrap();
        } else {
            h.b.stop_proxied_copy("sample", 1).await.unwrap();
        }
        h.b.tick_once().await;
        assert!(
            cap_notice(&h).starts_with("Stopped: Work"),
            "{}",
            cap_notice(&h)
        );
    }
}

/// A change that was running when the cap was reached can still start the copy, so an
/// engine that does not list it yet proves nothing.
#[tokio::test]
async fn s43_a_copy_that_is_being_changed_is_not_called_stopped() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    let hold = h.b.slugs.try_lock("sample").unwrap();
    h.b.tick_once().await;
    let copies = std::mem::take(&mut *h.p.live.lock().unwrap());
    h.b.tick_once().await;
    assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
    *h.p.live.lock().unwrap() = copies;
    drop(hold);
    h.b.tick_once().await;
    assert!(h.p.calls().contains(&"stop".to_owned()));
    assert!(cap_notice(&h).starts_with("Stopped"));
}

/// A paused copy, or one with only a paused part, is not a stopped one: every pass tries.
#[tokio::test]
async fn s43_a_paused_copy_is_stopped_before_it_is_called_stopped() {
    for tunnel in [false, true] {
        let h = deployed().await;
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
        {
            let c = &mut h.p.live.lock().unwrap()[0];
            *(if tunnel {
                &mut c.tunnel_status
            } else {
                &mut c.status
            }) = "paused".into();
        }
        h.p.fail.store(true, SeqCst);
        h.p.calls.lock().unwrap().clear();
        for _ in 0..2 {
            h.b.tick_once().await;
            assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
        }
        let stops = |calls: Vec<String>| calls.iter().filter(|c| *c == "stop").count();
        assert_eq!(stops(h.p.calls()), 2);
        h.p.fail.store(false, SeqCst);
        h.b.tick_once().await;
        assert!(cap_notice(&h).starts_with("Stopped"));
        let live = h.p.live.lock().unwrap()[0].clone();
        assert_eq!((&*live.status, &*live.tunnel_status), ("exited", "exited"));
    }
}

/// Without a listing nothing says that a stopped copy still is, so the notice waits for
/// the next one. What was open stays open.
#[tokio::test(start_paused = true)]
async fn s43_without_a_listing_nothing_is_called_stopped() {
    for hangs in [false, true] {
        let h = deployed().await;
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
        assert!(cap_notice(&h).starts_with("Stopped"));
        let run = |status: &str| {
            let c = &mut h.p.live.lock().unwrap()[0];
            c.status = status.into();
            c.tunnel_status = status.into();
        };
        run("running");
        let broken = if hangs {
            &h.p.status_hangs
        } else {
            &h.p.status_fails
        };
        broken.store(true, SeqCst);
        for _ in 0..2 {
            h.b.tick_once().await;
            assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
        }
        assert!(!h.b.get_proxies_state().unwrap().proxies[0].copies[0].stopped_by_cap);
        broken.store(false, SeqCst);
        h.p.fail.store(true, SeqCst);
        h.b.tick_once().await;
        broken.store(true, SeqCst);
        h.b.tick_once().await;
        assert!(
            cap_notice(&h).contains("sample (busy)"),
            "{}",
            cap_notice(&h)
        );
        broken.store(false, SeqCst);
        h.p.fail.store(false, SeqCst);
        h.b.tick_once().await;
        assert!(cap_notice(&h).starts_with("Stopped"));
        assert!(h.b.get_proxies_state().unwrap().proxies[0].copies[0].stopped_by_cap);
    }
}

/// The same for a copy that was stopped while the stop of another one of its proxy failed.
#[tokio::test(start_paused = true)]
async fn s43_without_a_listing_no_stop_beside_a_failed_one_is_shown() {
    let h = deployed_copies(1).await;
    h.add(1, "zeta");
    h.b.tick_once().await;
    let busy = ((1, "zeta"), Duration::ZERO);
    h.p.stop_fails.lock().unwrap().extend([busy]);
    h.change(1, |c| c.traffic.rx = Some(450_000_001));
    h.b.tick_once().await;
    let shown = || {
        let copies = h.b.get_proxies_state().unwrap().proxies.remove(0).copies;
        let shown = copies.into_iter().map(|c| (c.slug, c.stopped_by_cap));
        shown.collect::<BTreeMap<_, _>>()
    };
    let want = |sample| BTreeMap::from([("sample".into(), sample), ("zeta".into(), false)]);
    assert_eq!(shown(), want(true));
    h.p.status_fails.store(true, SeqCst);
    for _ in 0..2 {
        h.b.tick_once().await;
        assert_eq!(shown(), want(false));
        assert!(cap_notice(&h).contains("zeta (busy)"));
    }
    h.p.status_fails.store(false, SeqCst);
    h.p.calls.lock().unwrap().clear();
    h.b.tick_once().await;
    assert_eq!(shown(), want(true));
    assert_eq!(h.p.calls(), ["tick", "stop"]);
}

/// A copy that ran when its cap was reached runs again after a reset, also when Docker's
/// answer to the stop was lost. One that its owner stopped, or that was down, does not.
#[tokio::test(start_paused = true)]
async fn s43_a_lost_stop_answer_does_not_strand_a_copy() {
    #[derive(PartialEq, Debug)]
    enum Then {
        Reset,
        ResetDuringTheStop,
        OwnerStops,
        WasDown,
    }
    for then in [
        Then::Reset,
        Then::ResetDuringTheStop,
        Then::OwnerStops,
        Then::WasDown,
    ] {
        let h = deployed().await;
        let set = |status: &str| {
            let c = &mut h.p.live.lock().unwrap()[0];
            // Made by an earlier version: Docker, not the app, starts it after a crash.
            c.app_starts = false;
            c.traffic.rx = Some(900_000);
            c.status = status.into();
            c.tunnel_status = status.into();
        };
        set(if then == Then::WasDown {
            "exited"
        } else {
            "running"
        });
        h.p.stop_hangs.store(true, SeqCst);
        let tick = tokio::time::timeout(Duration::from_secs(240), h.b.tick_once());
        if then == Then::ResetDuringTheStop {
            let (_, started) = tokio::join!(tick, async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert!(!h.b.get_proxies_state().unwrap().proxies[0].copies[0].stopped_by_cap);
                h.p.live.lock().unwrap()[0].traffic.rx = Some(900_001);
                h.b.reset_proxy_usage(1).await
            });
            assert_eq!(started.unwrap(), ["sample"]);
        } else {
            let _ = tick.await;
        }
        h.p.stop_hangs.store(false, SeqCst);
        if then != Then::ResetDuringTheStop {
            set("exited");
            h.b.tick_once().await;
            assert!(cap_notice(&h).starts_with("Stopped"), "{then:?}");
        }
        if then == Then::OwnerStops {
            h.b.stop_proxied_copy("sample", 1).await.unwrap();
        }
        h.b.reset_proxy_usage(1).await.unwrap();
        h.b.tick_once().await;
        let runs = h.p.live.lock().unwrap()[0].status == "running";
        let back = matches!(then, Then::Reset | Then::ResetDuringTheStop);
        assert_eq!(runs, back, "{then:?}");
        // The stop without an answer is over by now.
        NOW.set(NOW.get() + 240);
        h.b.tick_once().await;
        assert!(!h.b.read(|db| db.records(1)).unwrap()[0].capped, "{then:?}");
    }
}

impl Harness {
    fn pair(&self, earner: &str, tunnel: &str) {
        let c = &mut self.p.live.lock().unwrap()[0];
        c.app_starts = false;
        (c.status, c.tunnel_status) = (earner.into(), tunnel.into());
    }
    /// Both parts are so, and the app starts them.
    fn is(&self, status: &str) {
        self.pair(status, status);
        self.p.live.lock().unwrap()[0].app_starts = true;
    }
    fn up(&self) -> bool {
        let live = self.p.live.lock().unwrap();
        live[0].status == "running" && live[0].tunnel_status == "running"
    }
    /// The cap is reached and the stop never answered, in a pass that is cut off.
    async fn unanswered_stop(&self) {
        self.pair("running", "running");
        self.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        self.p.stop_hangs.store(true, SeqCst);
        let pass = tokio::time::timeout(Duration::from_secs(60), self.b.tick_once());
        assert!(pass.await.is_err());
        self.p.stop_hangs.store(false, SeqCst);
    }
    /// Whether the record of a copy can be changed.
    fn records_change(&self, can: bool) {
        let sql = if can {
            "DROP TRIGGER full"
        } else {
            "CREATE TRIGGER full BEFORE UPDATE ON proxied_copies BEGIN SELECT RAISE(ABORT,'blocked'); END"
        };
        self.sql(sql);
    }
    fn sql(&self, sql: &str) {
        self.b
            .app
            .with_store(|s| s.connection().execute_batch(sql))
            .unwrap()
            .unwrap();
    }
    /// A reset without the start that belongs to it.
    fn uncap(&self) {
        let today = crate::ledger::Date::from_unix(NOW.get());
        let reset = |s: &_| crate::ledger::reset_state(s, today);
        self.b
            .write(|db| db.save_state(1, &reset(&db.load(1)?.1)))
            .unwrap();
    }
    fn capped(&self) -> bool {
        self.b.read(|db| db.records(1)).unwrap()[0].capped
    }
}

/// A stop goes to the tunnel first. When only that ended, the earner has no way out: the
/// copy is not back before both run.
#[tokio::test(start_paused = true)]
async fn s43_a_copy_with_only_its_earner_running_is_brought_back() {
    let h = deployed().await;
    h.unanswered_stop().await;
    h.pair("running", "exited");
    // The app ends between the reset and the start that belongs to it.
    h.uncap();
    h.b.tick_once().await;
    assert!(h.up());
}

/// A stop without an answer can still end the pair after a reset or a start brought it
/// back, so the app watches the copy until that stop is over.
#[tokio::test(start_paused = true)]
async fn s43_a_late_stop_does_not_leave_a_copy_down() {
    for by_hand in [false, true] {
        for late in ["exited", "running"] {
            let h = deployed().await;
            h.unanswered_stop().await;
            if by_hand {
                h.b.stop_proxied_copy("sample", 1).await.unwrap();
                h.b.reset_proxy_usage(1).await.unwrap();
                assert!(!h.up());
                h.b.start_proxied_copy("sample", 1).await.unwrap();
            } else {
                assert_eq!(h.b.reset_proxy_usage(1).await.unwrap(), ["sample"]);
            }
            assert!(h.up());
            for _ in 0..3 {
                h.b.tick_once().await;
                assert!(h.capped());
                let v = h.b.get_proxies_state().unwrap().proxies.remove(0);
                assert!(!v.copies[0].stopped_by_cap);
            }
            h.pair(late, "exited");
            NOW.set(NOW.get() + 200);
            h.b.tick_once().await;
            assert!(h.up() && h.capped(), "{by_hand} {late}");
            NOW.set(NOW.get() + 60);
            h.p.calls.lock().unwrap().clear();
            h.b.tick_once().await;
            assert!(!h.capped());
            assert_eq!(h.p.calls(), ["tick", "reread"]);
        }
    }
}

/// A start proves that the pair ran when it was asked for. Its answer can come after the
/// late stop ended the pair again, and after that stop could no longer take effect.
#[tokio::test(start_paused = true)]
async fn s43_a_slow_start_does_not_hide_a_late_stop() {
    for by in ["a reset", "hand", "a pass"] {
        let h = deployed().await;
        h.unanswered_stop().await;
        if by == "hand" {
            h.b.stop_proxied_copy("sample", 1).await.unwrap();
            h.b.reset_proxy_usage(1).await.unwrap();
        } else if by == "a pass" {
            h.pair("exited", "exited");
            h.uncap();
        }
        NOW.set(NOW.get() + 235);
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(8);
        let late = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(h.up());
            h.pair("exited", "exited");
            NOW.set(NOW.get() + 8);
        };
        let start = async {
            match by {
                "a reset" => drop(h.b.reset_proxy_usage(1).await.unwrap()),
                "hand" => h.b.start_proxied_copy("sample", 1).await.unwrap(),
                _ => h.b.tick_once().await,
            }
        };
        tokio::join!(start, late);
        h.b.tick_once().await;
        assert!(h.up(), "{by}");
        h.b.tick_once().await;
        assert!(h.up() && !h.capped());
    }
}

/// A pair that was up in the listing needs no start, so nobody asked for this machine's
/// IP. When it is down by the time its turn comes, it waits for a pass that asks.
#[tokio::test(start_paused = true)]
async fn s43_no_start_goes_out_without_asking_for_the_own_ip() {
    let h = deployed().await;
    h.unanswered_stop().await;
    h.b.reset_proxy_usage(1).await.unwrap();
    h.b.save_proxy(1, &other_server()).await.unwrap();
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        h.pair("exited", "exited");
    });
    assert!(!h.up() && h.capped());
    h.b.tick_once().await;
    assert!(h.up());
}

/// The answer to a later stop says nothing about the one before it.
#[tokio::test(start_paused = true)]
async fn s43_an_answered_stop_does_not_end_the_watch_for_an_earlier_one() {
    let h = deployed().await;
    h.unanswered_stop().await;
    h.b.tick_once().await;
    assert!(cap_notice(&h).starts_with("Stopped"));
    assert_eq!(h.b.reset_proxy_usage(1).await.unwrap(), ["sample"]);
    h.pair("exited", "exited");
    h.b.tick_once().await;
    assert!(h.up());
}

/// What its owner or its watchdog stopped stays down, also while a late stop is watched.
#[tokio::test(start_paused = true)]
async fn s43_a_watched_copy_stays_down_for_its_owner_and_its_watchdog() {
    for trip in [false, true] {
        let h = deployed().await;
        h.unanswered_stop().await;
        h.b.reset_proxy_usage(1).await.unwrap();
        if trip {
            h.pair("exited", "exited");
            h.p.live.lock().unwrap()[0].tripped = true;
        } else {
            h.b.stop_proxied_copy("sample", 1).await.unwrap();
        }
        for _ in 0..3 {
            h.b.tick_once().await;
        }
        h.b.reset_proxy_usage(1).await.unwrap();
        assert!(!h.up(), "{trip}");
    }
}

/// A fault in what is kept about a copy never keeps the cap from being held.
#[tokio::test]
async fn s43_an_unreadable_record_does_not_keep_a_copy_running() {
    for broken in ["acknowledged=x'FF'", "stopped_by_owner='?'"] {
        let h = deployed().await;
        h.b.app
            .with_store(|s| {
                s.connection()
                    .execute(&format!("UPDATE proxied_copies SET {broken}"), [])
            })
            .unwrap()
            .unwrap();
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
        assert!(!h.up(), "{broken}");
        assert!(cap_notice(&h).starts_with("Stopped"));
    }
    // One that cannot be marked is stopped too, and the fault is told.
    let h = deployed().await;
    h.b.app
        .with_store(|s| s.connection().execute_batch("CREATE TRIGGER full BEFORE UPDATE ON proxied_copies BEGIN SELECT RAISE(ABORT,'blocked'); END;"))
        .unwrap()
        .unwrap();
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    h.b.tick_once().await;
    assert!(!h.up());
    let told: i64 =
        h.b.app
            .with_store(|s| {
                let sql = "SELECT count(*) FROM runtime_events WHERE event='proxied_mark_error'";
                s.connection().query_row(sql, [], |r| r.get(0))
            })
            .unwrap()
            .unwrap();
    assert!(told > 0);
}

/// A pair that was stopped although its mark could not be written comes back all the same,
/// once that can be written, unless its owner or its watchdog stopped it.
#[tokio::test(start_paused = true)]
async fn s43_a_mark_that_could_not_be_written_is_written_later() {
    #[derive(PartialEq, Debug, Clone, Copy)]
    enum Then {
        Reset,
        Pass,
        BlockedReset,
        LateStop,
        Paused,
        WasDown,
        OwnerStops,
        Trips,
        Removed,
    }
    use Then::*;
    for then in [
        Reset,
        Pass,
        BlockedReset,
        LateStop,
        Paused,
        WasDown,
        OwnerStops,
        Trips,
        Removed,
    ] {
        let h = deployed().await;
        h.records_change(false);
        if then == LateStop {
            h.unanswered_stop().await;
        } else {
            let was = if then == Paused { "paused" } else { "running" };
            h.pair(was, was);
            h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        }
        if then == WasDown {
            // It ended while it was listed, before the stop.
            *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
            tokio::join!(h.b.tick_once(), async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                h.pair("exited", "exited");
            });
        } else {
            h.b.tick_once().await;
        }
        assert!(!h.up() && !h.capped());
        h.b.tick_once().await;
        if then == BlockedReset {
            h.b.reset_proxy_usage(1).await.unwrap();
            assert!(!h.up());
        }
        h.records_change(true);
        match then {
            Pass => {
                h.b.tick_once().await;
                assert!(h.capped() && h.b.owed.lock().unwrap().is_empty());
            }
            OwnerStops => h.b.stop_proxied_copy("sample", 1).await.unwrap(),
            Trips => h.p.live.lock().unwrap()[0].tripped = true,
            Removed => {
                let live = h.p.live.lock().unwrap().clone();
                h.b.remove_proxied_copy("sample", 1).await.unwrap();
                assert!(h.b.owed.lock().unwrap().is_empty());
                *h.p.live.lock().unwrap() = live;
            }
            _ => {}
        }
        if then == Trips {
            h.b.tick_once().await;
        }
        h.p.calls.lock().unwrap().clear();
        if then == BlockedReset {
            h.b.tick_once().await;
        } else {
            let started = h.b.reset_proxy_usage(1).await.unwrap();
            let back = matches!(then, Reset | Pass | LateStop | Paused);
            assert_eq!(started.len(), usize::from(back), "{then:?}");
        }
        if then == LateStop {
            h.pair("exited", "exited");
        }
        for _ in 0..2 {
            h.b.tick_once().await;
        }
        let back = !matches!(then, WasDown | OwnerStops | Trips | Removed);
        assert_eq!(h.up(), back, "{then:?}");
    }
}

/// A start that the app makes on its own and that does not end keeps neither the owner's
/// stop nor the other proxies waiting for long, however long the earner may take to stop.
/// Nobody knows how it ended, so the marks stay and the next pass looks.
#[tokio::test(start_paused = true)]
async fn s43_a_start_that_hangs_gives_way() {
    for (stop_timeout, limit) in [(0, 150), (300, 420)] {
        for release in [false, true] {
            let at = format!("{stop_timeout} {release}");
            let h = deployed().await;
            let mut s = service();
            s.docker.stop_timeout = stop_timeout;
            h.b.catalog.set_custom(vec![s]);
            if release {
                h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
                h.b.tick_once().await;
                h.uncap();
            } else {
                h.pair("exited", "exited");
                h.p.live.lock().unwrap()[0].app_starts = true;
            }
            *h.p.start_takes.lock().unwrap() = Duration::from_secs(3600);
            let began = tokio::time::Instant::now();
            let ((), (ended, said)) = tokio::join!(
                async {
                    h.b.tick_once().await;
                    assert_eq!(h.capped(), release, "{at}");
                    let took = began.elapsed().as_secs();
                    assert!(took <= limit, "{at}: {took}");
                },
                async {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let said = h.b.stop_proxied_copy("sample", 1).await;
                    (began.elapsed().as_secs(), said)
                }
            );
            said.unwrap_or_else(|e| panic!("{at} {ended}: {e}"));
            assert!(!h.up());
        }
    }
}

/// The minute passes follow each other at once when one took long. The owner who waits for
/// the service still has the next turn, and what they asked for stays.
#[tokio::test(start_paused = true)]
async fn s43_the_owner_goes_before_the_next_pass() {
    for stuck in ["start", "cap stop", "two proxies", "reset"] {
        let h = deployed().await;
        if stuck == "two proxies" {
            let mut v = values();
            v.insert("host".into(), "other.net".into());
            h.b.save_proxy(0, &v).await.unwrap();
            h.b.deploy_proxied_copy("sample", 2, &["account_risk".into()])
                .await
                .unwrap();
            let mut other = h.p.live.lock().unwrap()[0].clone();
            other.id = 2;
            h.p.live.lock().unwrap().push(other);
        }
        if stuck == "reset" {
            h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
            h.b.tick_once().await;
            assert!(h.capped());
        }
        let capped = stuck == "cap stop";
        if capped {
            h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
            h.p.stop_hangs.store(true, SeqCst);
        } else {
            for c in h.p.live.lock().unwrap().iter_mut() {
                (c.status, c.tunnel_status) = ("exited".into(), "exited".into());
            }
            h.p.start_hangs.store(true, SeqCst);
        }
        h.p.calls.lock().unwrap().clear();
        let cancel = CancellationToken::new();
        let owner = || h.b.read(|db| db.records(1)).unwrap()[0].owner;
        let reset = async {
            if stuck == "reset" {
                assert_eq!(h.b.reset_proxy_usage(1).await.unwrap(), [""; 0]);
            }
        };
        tokio::join!(h.b.run_ticker(cancel.clone()), reset, async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let said = h.b.stop_proxied_copy("sample", 1).await;
            if capped {
                // It had its turn, but Docker answers nobody.
                assert!(said.unwrap_err().contains("not confirmed"));
            } else {
                said.unwrap_or_else(|e| panic!("{stuck}: {e}"));
            }
            assert!(owner(), "{stuck}");
            h.p.stop_hangs.store(false, SeqCst);
            tokio::time::sleep(Duration::from_secs(600)).await;
            cancel.cancel();
        });
        let calls = h.p.calls();
        assert!(calls.iter().filter(|c| *c == "tick").count() > 2);
        if stuck == "start" || stuck == "reset" {
            let last = calls.iter().rposition(|c| c == "auto");
            assert!(last < calls.iter().position(|c| c == "stop"), "{calls:?}");
        }
        if capped {
            assert!(cap_notice(&h).starts_with("Stopped"));
            h.b.reset_proxy_usage(1).await.unwrap();
            assert!(!h.up());
        }
        assert!(owner() && h.b.turns.lock().unwrap()["sample"].waiting == 0);
    }
}

/// Changes of a service that wait one behind the other do not keep the cap from being held:
/// the pass has its turn after the first of them.
#[tokio::test(start_paused = true)]
async fn s43_a_row_of_changes_does_not_keep_the_cap_out() {
    let h = deployed().await;
    for id in 2..=5 {
        let mut v = values();
        v.insert("host".into(), format!("other-{id}.net"));
        assert_eq!(h.b.save_proxy(0, &v).await.unwrap().id, id);
    }
    h.pair("running", "running");
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    // A record that is still to be written at the start of a pass uses up no turn.
    let key = (1, "sample".to_owned());
    h.b.owed.lock().unwrap().insert(key, None);
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(90);
    let ack = ["account_risk".to_owned()];
    let deploy = |id, at| {
        let (b, ack) = (&h.b, &ack);
        async move {
            tokio::time::sleep(Duration::from_secs(at)).await;
            b.deploy_proxied_copy("sample", id, ack).await.unwrap();
        }
    };
    let cancel = CancellationToken::new();
    let began = tokio::time::Instant::now();
    let ticker = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.b.run_ticker(cancel.clone()).await
    };
    let stopped = async {
        while h.up() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let at = began.elapsed().as_secs();
        tokio::time::sleep(Duration::from_secs(400)).await;
        cancel.cancel();
        at
    };
    let (_, _, _, _, _, at) = tokio::join!(
        ticker,
        deploy(2, 0),
        deploy(3, 40),
        deploy(4, 130),
        deploy(5, 220),
        stopped
    );
    assert_eq!(at, 90);
    assert!(cap_notice(&h).starts_with("Stopped"));
}

const HANGS: Duration = Duration::from_secs(3600);

/// Proxies 1 to `n` with 1 GB each and a deployed copy that runs.
async fn deployed_copies(n: i64) -> Harness {
    let h = fixture();
    let mut v = values();
    v.insert("cap_gb".into(), "1".into());
    for id in 1..=n {
        v.insert("host".into(), format!("other-{id}.net"));
        assert_eq!(h.b.save_proxy(0, &v).await.unwrap().id, id);
        let ack = ["account_risk".into()];
        h.b.deploy_proxied_copy("sample", id, &ack).await.unwrap();
    }
    for id in 1..=n {
        let mut live = h.p.live.lock().unwrap();
        live.push(LiveCopy {
            id,
            slug: "sample".into(),
            status: "running".into(),
            tunnel_status: "running".into(),
            app_starts: true,
            traffic: Traffic {
                tunnel_id: "t1".into(),
                rx: Some(1),
                tx: Some(0),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    h
}
impl Harness {
    fn change(&self, id: i64, f: impl Fn(&mut LiveCopy)) {
        let mut live = self.p.live.lock().unwrap();
        live.iter_mut().filter(|c| c.id == id).for_each(f)
    }
    fn set_down(&self, id: i64) {
        self.change(id, |c| {
            (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
        });
    }
    /// One more running copy, of another service.
    fn add(&self, id: i64, slug: &str) {
        self.sql(&format!(
            "INSERT INTO proxied_copies(proxy_id,slug,created_at,acknowledged) \
             VALUES({id},'{slug}','','')"
        ));
        let known = |db: crate::db::Db<'_>| {
            let mut s = db.load(id)?.1;
            let tunnel = crate::ledger::Tunnel {
                revision: s.revision,
                ..Default::default()
            };
            s.tunnels.insert(slug.into(), tunnel);
            db.save_state(id, &s)
        };
        self.b.write(known).unwrap();
        let mut live = self.p.live.lock().unwrap();
        let mut copy = live.iter().find(|c| c.id == id).unwrap().clone();
        copy.slug = slug.into();
        copy.traffic.tunnel_id = format!("{slug}-{id}");
        live.push(copy);
    }
    fn copy(&self, slug: &str, f: impl FnOnce(&mut LiveCopy)) {
        let mut live = self.p.live.lock().unwrap();
        f(live.iter_mut().find(|c| c.slug == slug).unwrap())
    }
    fn runs(&self, id: i64) -> bool {
        let live = self.p.live.lock().unwrap();
        live.iter().any(|c| c.id == id && c.runs())
    }
    fn used(&self, id: i64) -> u64 {
        self.b.read(|db| db.load(id)).unwrap().1.used_bytes
    }
    fn cap_notices(&self) -> usize {
        let said =
            |e: &AppEvent| matches!(e, AppEvent::Notice { scope, .. } if scope == "proxy-cap");
        self.sink.events().iter().filter(|e| said(e)).count()
    }
}

/// A cap that a listing shows as reached is held before the app starts anything, however
/// many copies are down in it and whoever had the last turn.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_goes_before_the_starts_of_the_same_pass() {
    // With an earlier start of its copy, and with the highest ID and none.
    for (full, earlier) in [(1, true), (4, false)] {
        let h = deployed_copies(4).await;
        if earlier {
            h.set_down(full);
            h.b.tick_once().await;
            assert!(h.runs(full));
        }
        h.change(full, |c| c.traffic.rx = Some(870_000_000));
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            h.b.tick_once().await;
        }
        assert_eq!(h.used(full), 870_000_000);
        h.change(full, |c| c.traffic.rx = Some(900_000_000));
        let down = (1..=4).filter(|id| *id != full).collect::<Vec<_>>();
        down.iter().for_each(|id| h.set_down(*id));
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(80);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        let traffic = async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if h.runs(full) {
                    h.change(full, |c| *c.traffic.rx.as_mut().unwrap() += 500_000);
                }
            }
        };
        tokio::select! {
            () = traffic => {}
            () = async {
                h.b.tick_once().await;
                h.b.tick_once().await;
            } => {}
        }
        let mut want = vec![format!("stop {full} sample 0")];
        want.extend(
            (0..)
                .zip(&down)
                .map(|(n, id)| format!("auto {id} sample {}", n * 80)),
        );
        assert_eq!(since(&h, began), want);
        assert_eq!(h.used(full), 900_000_000);
        assert!(!h.runs(full) && down.iter().all(|id| h.runs(*id)));
    }
}

/// A copy that runs is stopped before the pass looks again at others of its proxy that are
/// down, also when the app started it once, or the one that it replaces.
#[tokio::test(start_paused = true)]
async fn s43_a_running_copy_waits_for_no_look_at_one_that_is_down() {
    for (recovered, replaced) in [(false, true), (true, true), (true, false)] {
        let h = deployed_copies(1).await;
        let copy = h.p.live.lock().unwrap()[0].clone();
        if recovered {
            h.set_down(1);
            h.b.tick_once().await;
            assert!(h.runs(1));
        }
        if replaced {
            h.b.remove_proxied_copy("sample", 1).await.unwrap();
            assert!(h.b.read(|db| db.records(0)).unwrap().is_empty());
            let ack = ["account_risk".into()];
            h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
            let mut new = copy.clone();
            new.traffic.tunnel_id = "t2".into();
            h.p.live.lock().unwrap().push(new);
        }
        for slug in ["zeta", "zulu"] {
            h.sql(&format!(
                "INSERT INTO proxied_copies(proxy_id,slug,created_at,acknowledged,stopped_by_owner) \
                 VALUES(1,'{slug}','','',1)"
            ));
            let mut down = copy.clone();
            down.slug = slug.into();
            (down.status, down.tunnel_status) = ("exited".into(), "exited".into());
            down.traffic = Traffic::default();
            h.p.live.lock().unwrap().push(down);
        }
        h.b.tick_once().await;
        let used = h.used(1);
        let sample = |f: &dyn Fn(&mut LiveCopy)| {
            let mut live = h.p.live.lock().unwrap();
            f(live.iter_mut().find(|c| c.slug == "sample").unwrap());
        };
        sample(&|c| *c.traffic.rx.as_mut().unwrap() += 900_000_000 - used);
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(40);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        let traffic = async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                sample(&|c| {
                    if c.runs() {
                        *c.traffic.rx.as_mut().unwrap() += 1_000_000;
                    }
                });
            }
        };
        tokio::select! {
            biased;
            () = traffic => {}
            () = async {
                h.b.tick_once().await;
                h.b.tick_once().await;
            } => {}
        }
        let at = format!("{recovered} {replaced}");
        assert_eq!(since(&h, began), ["stop 1 sample 40"], "{at}");
        assert_eq!(h.used(1), 940_000_000, "{at}");
    }
}

/// A proxy with 870 MB of the 900 MB that it may use, all by its copy `up`. The owner has
/// stopped the other one, `down`. A listing takes 10 s.
async fn one_down_and_one_near_the_cap(down: &str, up: &str) -> Harness {
    let h = deployed_copies(1).await;
    h.add(1, "zeta");
    h.b.stop_proxied_copy(down, 1).await.unwrap();
    h.copy(up, |c| *c.traffic.rx.as_mut().unwrap() += 870_000_000);
    let used = h.used(1);
    h.copy(up, |c| *c.traffic.rx.as_mut().unwrap() -= used);
    h.b.tick_once().await;
    assert_eq!(h.used(1), 870_000_000);
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    h.p.order.lock().unwrap().clear();
    h
}

/// A copy that is started while the listing of a pass is on its way runs as well, and waits
/// for no slow stop of another one.
#[tokio::test(start_paused = true)]
async fn s43_a_copy_started_during_the_listing_waits_for_no_slow_stop() {
    let slow = Duration::from_secs(90);
    for (how, zeta_takes, at, used) in [
        ("start", slow, 10, 905_000_000),
        ("deploy", slow, 10, 905_000_000),
        ("release", slow, 10, 1_805_000_000),
        ("start", Duration::ZERO, 10, 905_000_000),
        ("start before", slow, 10, 912_500_000),
    ] {
        let h = one_down_and_one_near_the_cap("sample", "zeta").await;
        let add = |slug, bytes| h.copy(slug, |c| *c.traffic.rx.as_mut().unwrap() += bytes);
        let mut fails = BTreeMap::from([((1, "zeta"), Duration::ZERO)]);
        if how == "release" {
            // Its cap was reached before, and stopped sample.
            h.b.start_proxied_copy("sample", 1).await.unwrap();
            *h.p.stop_fails.lock().unwrap() = fails.clone();
            add("zeta", 30_000_000);
            h.b.tick_once().await;
            assert!(!h.b.read(|db| db.records(1)).unwrap()[0].owner);
            add("zeta", 870_000_000);
        }
        if how == "start before" {
            h.b.start_proxied_copy("sample", 1).await.unwrap();
        }
        add("zeta", 30_000_000);
        fails.insert((1, "zeta"), zeta_takes);
        *h.p.stop_fails.lock().unwrap() = fails;
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(4);
        *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(4);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        let traffic = async {
            for second in 1..=600 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if how == "start before" || second >= 7 {
                    h.copy("sample", |c| {
                        if c.runs() {
                            *c.traffic.rx.as_mut().unwrap() += 1_250_000;
                        }
                    });
                }
            }
        };
        let start = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let ack = ["account_risk".into()];
            match how {
                "start" => h.b.start_proxied_copy("sample", 1).await.unwrap(),
                "deploy" => {
                    h.copy("sample", |c| {
                        (c.status, c.tunnel_status) = ("running".into(), "running".into())
                    });
                    h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
                }
                "release" => {
                    let more = [("cap_gb".into(), "2".into())].into();
                    h.b.save_proxy(1, &more).await.unwrap();
                }
                _ => {}
            }
        };
        tokio::select! {
            biased;
            () = traffic => {}
            _ = async {
                tokio::join!(h.b.tick_once(), start);
                h.b.tick_once().await;
            } => {}
        }
        let order = since(&h, began);
        let stops = order.iter().filter(|c| c.starts_with("stop 1 sample"));
        let want = [&format!("stop 1 sample {at}")];
        assert_eq!(stops.collect::<Vec<_>>(), want, "{how}: {order:?}");
        assert_eq!(h.used(1), used, "{how}");
    }
}

/// One that the owner has stopped again by then was not stopped by the cap, and stays down
/// in the next period.
#[tokio::test(start_paused = true)]
async fn s43_a_copy_started_and_stopped_during_the_listing_stays_down() {
    let h = one_down_and_one_near_the_cap("sample", "zeta").await;
    h.copy("zeta", |c| *c.traffic.rx.as_mut().unwrap() += 30_000_000);
    let began = tokio::time::Instant::now();
    let (_, started, stopped) = tokio::join!(
        h.b.tick_once(),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.b.start_proxied_copy("sample", 1).await
        },
        async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            h.b.stop_proxied_copy("sample", 1).await
        }
    );
    started.unwrap();
    stopped.unwrap();
    // The one at 4 s is the owner's.
    assert_eq!(since(&h, began), ["stop 1 sample 4", "stop 1 zeta 10"]);
    let record = h.b.read(|db| db.records(1)).unwrap().remove(0);
    assert!(record.owner && !record.capped);
    h.b.reset_proxy_usage(1).await.unwrap();
    h.b.tick_once().await;
    assert!(!h.p.live.lock().unwrap()[0].runs());
}

/// Nor does the one that runs wait for a copy that was started during the listing, also when
/// that one is stopped or removed again before the listing is there.
#[tokio::test(start_paused = true)]
async fn s43_a_running_copy_waits_for_none_that_was_started_during_the_listing() {
    for (down, up) in [("sample", "zeta"), ("zeta", "sample")] {
        for then in ["runs", "stop", "remove", "crash"] {
            let h = one_down_and_one_near_the_cap(down, up).await;
            h.copy(up, |c| *c.traffic.rx.as_mut().unwrap() += 30_000_000);
            *h.p.status_takes.lock().unwrap() = Duration::from_secs(40);
            let began = tokio::time::Instant::now();
            let traffic = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    h.copy(up, |c| {
                        if c.runs() {
                            *c.traffic.rx.as_mut().unwrap() += 1_500_000
                        }
                    });
                }
            };
            let start = async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                h.b.start_proxied_copy(down, 1).await.unwrap()
            };
            let undo = async {
                tokio::time::sleep(Duration::from_secs(8)).await;
                match then {
                    "stop" => h.b.stop_proxied_copy(down, 1).await.unwrap(),
                    "remove" => h.b.remove_proxied_copy(down, 1).await.unwrap(),
                    "crash" => h.copy(down, |c| {
                        (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
                    }),
                    _ => {}
                }
            };
            tokio::select! {
                biased;
                () = traffic => {}
                _ = async {
                    tokio::join!(h.b.tick_once(), start, undo);
                    h.b.tick_once().await;
                } => {}
            }
            let mut order = since(&h, began);
            order.sort();
            let mut want = vec![format!("stop 1 {up} 40")];
            match then {
                "stop" => want.push(format!("stop 1 {down} 8")),
                "remove" => {}
                _ => want.push(format!("stop 1 {down} 40")),
            }
            want.sort();
            assert_eq!(order, want, "{down} {then}");
            assert_eq!(h.used(1), 960_000_000, "{down} {then}");
            // Only what the cap stopped is marked so.
            let capped = |slug| {
                let records = h.b.read(|db| db.records(1)).unwrap();
                records.iter().any(|r| r.slug == slug && r.capped)
            };
            assert!(capped(up), "{down} {then}");
            assert_eq!(capped(down), then == "runs", "{down} {then}");
        }
    }
}

/// Services do not wait for each other, however long a stop takes. Two copies of the same
/// one are stopped one after the other. Each proxy is told of when its own stops are over.
#[tokio::test(start_paused = true)]
async fn s43_no_service_waits_for_the_cap_stop_of_another() {
    for (slow, quick) in [("sample", "zeta"), ("zeta", "sample")] {
        for takes in [Duration::from_secs(90), HANGS] {
            let h = capped_copies(2).await;
            h.add(1, "zeta");
            if quick == "zeta" {
                h.add(2, "zeta");
            }
            h.p.live
                .lock()
                .unwrap()
                .retain(|c| c.id == 1 || c.slug == quick);
            h.p.stop_fails.lock().unwrap().insert((1, slow), takes);
            *h.p.stop_takes.lock().unwrap() = Duration::from_secs(10);
            let began = tokio::time::Instant::now();
            let ((), ()) = tokio::join!(h.b.tick_once(), async {
                tokio::time::sleep(Duration::from_secs(19)).await;
                assert_eq!(h.cap_notices(), 0);
                tokio::time::sleep(Duration::from_secs(2)).await;
                assert_eq!(h.cap_notices(), 1);
                assert!(h.b.untold.lock().unwrap().iter().eq([&1]));
            });
            let mut order = since(&h, began);
            order.sort();
            let mut want = [
                format!("stop 1 {slow} 0"),
                format!("stop 1 {quick} 0"),
                format!("stop 2 {quick} 10"),
            ];
            want.sort();
            assert_eq!(order, want);
            assert_eq!(h.cap_notices(), 2);
            // The one that failed is open, and only that.
            let open = h.b.unstopped.lock().unwrap().clone();
            assert!(open[&1].keys().eq([slow]) && open[&2].is_empty());
            let said = h.sink.events().into_iter().filter_map(|e| match e {
                AppEvent::Notice { scope, message } if scope == "proxy-cap" => Some(message),
                _ => None,
            });
            let said = said.collect::<Vec<_>>();
            assert!(said[0].starts_with("Stopped: "), "{said:?}");
            assert!(
                said[1].contains(&format!("{slow} (")) && !said[1].contains(&format!("{quick} (")),
                "{said:?}"
            );
        }
    }
}

/// A pass that is cut off during several stops leaves nothing out, nor does the app when it
/// closes: the next one stops them all, and they come back in the next period.
#[tokio::test(start_paused = true)]
async fn s43_several_open_stops_can_be_cut_off() {
    for closes in [false, true] {
        let mut h = capped_copies(3).await;
        h.p.live.lock().unwrap().retain(|c| c.id == 1);
        h.add(1, "zeta");
        h.add(1, "other");
        h.p.stop_hangs.store(true, SeqCst);
        let began = tokio::time::Instant::now();
        let cut = tokio::time::timeout(Duration::from_secs(30), h.b.tick_once());
        assert!(cut.await.is_err());
        let mut order = since(&h, began);
        order.sort();
        assert_eq!(
            order,
            ["stop 1 other 0", "stop 1 sample 0", "stop 1 zeta 0"]
        );
        assert!(h.runs(1) && h.cap_notices() == 0);
        for slug in ["other", "sample", "zeta"] {
            assert!(h.b.slugs.try_lock(slug).is_ok(), "{slug}");
        }
        let used = h.used(1);
        h.p.stop_hangs.store(false, SeqCst);
        if closes {
            let services = ServiceManager::new(
                h.b.app.clone(),
                Arc::new(Catalog::load_entries([], None).unwrap()),
            );
            services.catalog_provider().set_custom(vec![service()]);
            h.b = ProxyBindings::new(h.b.app.clone(), &services, Some(h.p.clone()));
            h.b.now = || NOW.get();
        }
        for _ in 0..2 {
            h.b.tick_once().await;
            // What was not told yet is not known after a restart. The list shows the cap.
            assert_eq!(h.cap_notices(), usize::from(!closes));
        }
        assert!(!h.runs(1) && h.used(1) == used);
        let records = h.b.read(|db| db.records(1)).unwrap();
        assert!(records.len() == 3 && records.iter().all(|r| r.capped && !r.owner));
        assert!(h.b.unstopped.lock().unwrap()[&1].is_empty());
        assert!(h.b.owed.lock().unwrap().is_empty());
    }
}

/// A cap stop that found its service busy gets it before the app uses it for anything else:
/// within a second while another service is stopped, or else before the next thing that the
/// pass does.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_stop_gets_a_service_that_is_free_again() {
    let secs = Duration::from_secs;
    for (quiet, carrier) in [("sample", "zeta"), ("zeta", "sample")] {
        // How long a listing, the deploy and the quiet stop take, and when the carrier's
        // stop comes, with the bytes per second and in all.
        for (case, listing, deploy, slow, at, rate, used) in [
            (
                "a slow listing next",
                25,
                30,
                30,
                30,
                1_500_000,
                945_000_000,
            ),
            ("a recovery next", 0, 20, 30, 20, 1_000_000, 920_000_000),
            ("during a recovery", 0, 20, 0, 81, 1_000_000, 981_000_000),
        ] {
            let h = deployed_copies(3).await;
            h.b.catalog.set_custom(vec![
                service(),
                ServiceRecord {
                    slug: "zeta".into(),
                    ..service()
                },
            ]);
            h.sql(
                "INSERT INTO deployments(slug,container_id,name,image,status,runtime,custom_image,created_at,updated_at) \
                 SELECT 'zeta',container_id,name,image,status,runtime,custom_image,created_at,updated_at \
                 FROM deployments WHERE slug='sample'",
            );
            h.add(1, "zeta");
            h.add(3, "zeta");
            h.sql(
                "UPDATE proxied_copies SET acknowledged=(SELECT max(acknowledged) FROM proxied_copies)",
            );
            // On 2 only the deploy, and on 3 what is down.
            let down = |slug: &str| match case {
                "a slow listing next" => false,
                "a recovery next" => slug == carrier,
                _ => true,
            };
            h.p.live
                .lock()
                .unwrap()
                .retain(|c| c.id == 1 || (c.id == 3 && down(&c.slug)));
            h.b.tick_once().await;
            let used_before = h.used(1);
            h.copy(carrier, |c| {
                *c.traffic.rx.as_mut().unwrap() += 870_000_000 - used_before
            });
            h.b.tick_once().await;
            assert_eq!(h.used(1), 870_000_000);
            h.copy(carrier, |c| *c.traffic.rx.as_mut().unwrap() += 30_000_000);
            for c in h.p.live.lock().unwrap().iter_mut().filter(|c| c.id == 3) {
                (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
            }
            h.p.stop_slow.lock().unwrap().insert((1, quiet), secs(slow));
            *h.p.status_takes.lock().unwrap() = secs(listing);
            *h.p.deploy_takes.lock().unwrap() = secs(deploy);
            *h.p.start_takes.lock().unwrap() = secs(80);
            // The quiet service's copy is started first.
            let first = (Try::Start, 3, carrier.to_owned());
            let now = tokio::time::Instant::now();
            h.b.tries.lock().unwrap().insert(first, now);
            h.p.order.lock().unwrap().clear();
            let began = tokio::time::Instant::now();
            let cancel = CancellationToken::new();
            let ack = ["account_risk".into()];
            tokio::join!(
                biased;
                async {
                    for _ in 0..400 {
                        tokio::time::sleep(secs(1)).await;
                        h.copy(carrier, |c| {
                            if c.runs() {
                                *c.traffic.rx.as_mut().unwrap() += rate
                            }
                        });
                    }
                    cancel.cancel()
                },
                async {
                    h.b.deploy_proxied_copy(carrier, 2, &ack).await.unwrap();
                },
                async {
                    tokio::time::sleep(secs(1)).await;
                    h.b.run_ticker(cancel.clone()).await
                }
            );
            let order = since(&h, began);
            let at_ = format!("{carrier}, {case}: {order:?}");
            let stop = format!("stop 1 {carrier} {at}");
            let place = order.iter().position(|c| *c == stop).expect(&at_);
            let stops = order.iter().filter(|c| c.starts_with("stop 1"));
            assert_eq!(stops.count(), 2, "{at_}");
            // The app starts what is down, the carrier's service only after that.
            let auto = |slug| {
                let start = format!("auto 3 {slug} ");
                order.iter().position(|c| c.starts_with(&start))
            };
            assert_eq!(auto(carrier).is_some(), down(carrier), "{at_}");
            assert_eq!(auto(quiet).is_some(), down(quiet), "{at_}");
            assert!(auto(carrier).is_none_or(|x| x > place), "{at_}");
            assert!(auto(quiet).is_none_or(|x| x < place), "{at_}");
            assert_eq!(h.used(1), used, "{at_}");
            let said = h.sink.events().into_iter().filter_map(|e| match e {
                AppEvent::Notice { scope, message } if scope == "proxy-cap" => Some(message),
                _ => None,
            });
            let said = said.collect::<Vec<_>>();
            assert!(
                said.len() == 1 && said[0].starts_with("Stopped: "),
                "{said:?}"
            );
        }
    }
}

/// Copies of one service keep their order while it is busy: the first one gets it when it is
/// free, also when the stop of another service ends just then.
#[tokio::test(start_paused = true)]
async fn s43_no_copy_goes_ahead_of_one_that_waits_for_the_service() {
    let (secs, now) = (Duration::from_secs, Duration::ZERO);
    for (shared, quiet) in [("sample", "zeta"), ("zeta", "sample")] {
        for (carrier, slow) in [(1, 2), (2, 1)] {
            for refused in [true, false] {
                let h = deployed_copies(3).await;
                let mut other = service();
                other.slug = "zeta".into();
                let mut services = vec![service(), other];
                for s in &mut services {
                    s.docker.stop_timeout = 90;
                }
                h.b.catalog.set_custom(services);
                h.sql(
                    "INSERT INTO deployments(slug,container_id,name,image,status,runtime,custom_image,created_at,updated_at) \
                     SELECT 'zeta',container_id,name,image,status,runtime,custom_image,created_at,updated_at \
                     FROM deployments WHERE slug='sample'",
                );
                h.add(1, "zeta");
                h.add(2, "zeta");
                // The shared service on 1 and 2, the quiet one on 1.
                let there =
                    |c: &LiveCopy| c.slug == shared && c.id < 3 || c.slug == quiet && c.id == 1;
                h.p.live.lock().unwrap().retain(there);
                let add = |id: i64, bytes: u64| {
                    let mut live = h.p.live.lock().unwrap();
                    let mut mine = live.iter_mut().filter(|c| c.id == id && c.slug == shared);
                    *mine.next().unwrap().traffic.rx.as_mut().unwrap() += bytes;
                };
                h.b.tick_once().await;
                for id in [1, 2] {
                    add(id, 870_000_000 - h.used(id));
                }
                h.b.tick_once().await;
                assert_eq!((h.used(1), h.used(2)), (870_000_000, 870_000_000));
                add(slow, 30_000_000);
                if refused {
                    let all = [(slow, "sample"), (slow, "zeta")];
                    h.p.stop_fails.lock().unwrap().extend(all.map(|c| (c, now)));
                    h.b.tick_once().await;
                    h.p.stop_fails.lock().unwrap().clear();
                    tokio::time::sleep(secs(10)).await;
                }
                add(carrier, 30_000_000);
                let takes = [
                    ((1, quiet), Duration::from_millis(19_750)),
                    ((slow, shared), secs(90)),
                ];
                h.p.stop_slow.lock().unwrap().extend(takes);
                *h.p.deploy_takes.lock().unwrap() = Duration::from_millis(20_500);
                *h.p.status_takes.lock().unwrap() = Duration::from_millis(5);
                h.p.order.lock().unwrap().clear();
                let began = tokio::time::Instant::now();
                let cancel = CancellationToken::new();
                let ack = ["account_risk".into()];
                let (_, deployed, _) = tokio::join!(
                    biased;
                    async {
                        for _ in 0..400 {
                            tokio::time::sleep(secs(1)).await;
                            let live = h.p.live.lock().unwrap().clone();
                            if live.iter().any(|c| c.id == carrier && c.slug == shared && c.runs()) {
                                add(carrier, 1_000_000)
                            }
                        }
                        cancel.cancel()
                    },
                    h.b.deploy_proxied_copy(shared, 3, &ack),
                    async {
                        tokio::time::sleep(secs(1)).await;
                        h.b.run_ticker(cancel.clone()).await
                    }
                );
                deployed.unwrap();
                // One that was refused before is second. Without that the lower ID is first.
                let first = if refused || carrier == 1 {
                    carrier
                } else {
                    slow
                };
                let (at, used) = if first == carrier {
                    (20, 920_000_000)
                } else {
                    (110, 1_010_000_000)
                };
                let order = since(&h, began);
                let case = format!("{shared} {carrier} {refused}: {order:?}");
                let stops = order
                    .iter()
                    .filter(|c| c.contains(shared) && c.starts_with("stop"));
                let stops = stops.cloned().collect::<Vec<_>>();
                let second = carrier + slow - first;
                assert!(
                    stops[0].starts_with(&format!("stop {first} {shared} 20")),
                    "{case}"
                );
                assert!(
                    stops[1].starts_with(&format!("stop {second} {shared} ")),
                    "{case}"
                );
                assert!(
                    stops.contains(&format!("stop {carrier} {shared} {at}")),
                    "{case}"
                );
                assert_eq!((stops.len(), h.used(carrier)), (2, used), "{case}");
            }
        }
    }
}

/// A service that is still busy when the last other stop ends is tried on while the next one
/// begins in that moment.
#[tokio::test(start_paused = true)]
async fn s43_a_busy_service_is_tried_while_any_other_is_stopped() {
    for names in [
        ["other", "sample", "zeta"],
        ["sample", "zeta", "other"],
        ["zeta", "sample", "other"],
    ] {
        let [late, next, first] = names;
        let h = capped_copies(1).await;
        for slug in names.into_iter().filter(|s| *s != "sample") {
            h.add(1, slug);
        }
        h.p.stop_slow.lock().unwrap().extend([
            ((1, first), Duration::from_millis(10_500)),
            ((1, next), Duration::from_secs(80)),
        ]);
        let began = tokio::time::Instant::now();
        let hold = async |slug: &str, millis| {
            let held = h.b.slugs.try_lock(slug).unwrap();
            tokio::time::sleep(Duration::from_millis(millis)).await;
            drop(held)
        };
        tokio::join!(
            biased;
            hold(late, 15_200),
            hold(next, 10_200),
            h.b.tick_once()
        );
        let want = [
            format!("stop 1 {first} 0"),
            format!("stop 1 {next} 10"),
            format!("stop 1 {late} 15"),
        ];
        let order = since(&h, began);
        assert_eq!(order[..2], want[..2]);
        // Within a second.
        assert!(
            [15, 16]
                .iter()
                .any(|at| order[2] == format!("stop 1 {late} {at}")),
            "{order:?}"
        );
        assert_eq!(h.cap_notices(), 1);
    }
}

/// A service that is free again around the last try of a due stop does not go to a recovery
/// first.
#[tokio::test(start_paused = true)]
async fn s43_a_recovery_takes_no_service_from_a_due_stop() {
    for later in 0..=3 {
        let h = deployed_copies(2).await;
        h.b.tick_once().await;
        h.set_down(2);
        h.change(1, |c| c.traffic.rx = Some(900_000_001));
        *h.p.own_takes.lock().unwrap() = Duration::from_secs(5);
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(110);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        let held = h.b.hold("sample").await.unwrap();
        tokio::join!(biased; h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            for _ in 0..later {
                tokio::task::yield_now().await
            }
            drop(held);
            h.b.tick_once().await
        });
        let order = since(&h, began);
        assert_eq!(order[0], "stop 1 sample 5", "{later} {order:?}");
        assert!(!h.runs(1) && h.runs(2), "{later} {order:?}");
    }
}

/// What a pass can do with a copy on 2 while the copy of the same service on 1 is due.
async fn due_and_another(what: &str) -> Harness {
    let h = deployed_copies(2).await;
    h.b.tick_once().await;
    if what == "release" {
        h.change(2, |c| c.traffic.rx = Some(900_000_001));
        h.b.tick_once().await;
        assert!(!h.runs(2));
        // Past the reset day.
        NOW.set(NOW.get() + 7 * 86_400);
    }
    h.set_down(2);
    h.change(2, |c| {
        c.tripped = what == "trip check";
        if what == "look" {
            c.traffic.rx = Some(900_000_001)
        }
    });
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.p.order.lock().unwrap().clear();
    h
}

/// Another thread can let go of a service right after a due stop was refused it. Whatever
/// the pass does next with this service comes after that stop all the same.
#[tokio::test(start_paused = true)]
async fn s43_nothing_takes_a_service_that_a_due_stop_waits_for() {
    // With how often the stop is refused before that.
    for (what, refused) in [
        ("look", 2),
        ("trip check", 2),
        ("recovery", 3),
        ("release", 3),
    ] {
        let h = due_and_another(what).await;
        let (_, guard) = h.b.slugs.try_lock("sample").unwrap();
        let let_go: Seam = Box::new(move |_| drop(guard));
        h.b.seams
            .lock()
            .unwrap()
            .insert("refused", (refused, let_go));
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(1);
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(40);
        let began = tokio::time::Instant::now();
        tokio::join!(h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            // What looks again takes this long.
            *h.p.status_takes.lock().unwrap() = Duration::from_secs(40);
        });
        assert!(h.b.seams.lock().unwrap().is_empty(), "{what}");
        let order = since(&h, began);
        assert_eq!(order[0], "stop 1 sample 1", "{what} {order:?}");
        let starts = order.iter().filter(|c| c.starts_with("auto 2")).count();
        let down = ["look", "trip check"].contains(&what);
        assert_eq!(starts, usize::from(!down), "{what} {order:?}");
        assert!(!h.runs(1) && h.runs(2) != down, "{what}");
        // The look that gave the service back is made up for in the same pass.
        let open = h.b.unstopped.lock().unwrap().clone();
        assert!(open.values().all(|o| o.is_empty()), "{what} {open:?}");
    }
}

/// The owner can stop or remove a copy after the listing, just before the pass takes the
/// service for its cap stop or just after it was refused it. Then there is no cap stop.
#[tokio::test(start_paused = true)]
async fn s43_no_cap_stop_follows_one_of_the_owner() {
    for (point, removed) in [
        ("before", false),
        ("before", true),
        ("refused", false),
        ("refused", true),
    ] {
        let h = due_and_another("recovery").await;
        *h.p.own_takes.lock().unwrap() = Duration::from_secs(5);
        *h.p.start_takes.lock().unwrap() = Duration::from_secs(80);
        let (_, guard) = h.b.slugs.try_lock("sample").unwrap();
        let p = h.p.clone();
        // What the owner's change leaves before it lets go of the service.
        let act: Seam = Box::new(move |b| {
            p.live.lock().unwrap().retain(|c| !removed || c.id != 1);
            for c in p.live.lock().unwrap().iter_mut().filter(|c| c.id == 1) {
                (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
            }
            let sql = if removed {
                "DELETE FROM proxied_copies WHERE proxy_id=1"
            } else {
                "UPDATE proxied_copies SET stopped_by_owner=1 WHERE proxy_id=1"
            };
            let written = b.app.with_store(|s| s.connection().execute_batch(sql));
            written.unwrap().unwrap();
            b.stop_ended(1, "sample", None);
            drop(guard)
        });
        h.b.seams.lock().unwrap().insert(point, (3, act));
        h.b.tick_once().await;
        assert!(h.b.seams.lock().unwrap().is_empty());
        h.b.tick_once().await;
        let order = h.p.order.lock().unwrap().clone();
        let order = order.iter().map(|c| (c.0, c.1)).collect::<Vec<_>>();
        assert_eq!(order, [("auto", 2)], "{point} {removed}");
        assert_eq!(h.b.tried(Try::Stop, 1, "sample"), None);
        let left = h.b.read(|db| db.records(1)).unwrap();
        assert!(left.iter().all(|r| r.owner && !r.capped));
        assert_eq!(left.is_empty(), removed);
        assert!(!h.runs(1) && h.runs(2) && h.cap_notices() == 1);
    }
}

/// A service that the app only had to see who is next is no part of its turn.
#[tokio::test(start_paused = true)]
async fn s43_a_service_that_is_given_back_uses_up_no_turn() {
    let h = fixture();
    for given_back in [true, false] {
        let (_, hold) = h.b.try_hold("sample", TURN).unwrap();
        tokio::time::sleep(TURN).await;
        if given_back {
            hold.give_back()
        } else {
            drop(hold)
        }
        h.b.turns
            .lock()
            .unwrap()
            .entry("sample".into())
            .or_default()
            .waiting = 1;
        assert_eq!(h.b.try_hold("sample", TURN).is_some(), given_back);
        h.b.turns.lock().unwrap().clear();
    }
}

/// When a change that waits has the turn, neither the due stop nor what comes after it
/// takes the service, and the pass ends.
#[tokio::test(start_paused = true)]
async fn s43_a_pass_leaves_the_turn_to_a_change_that_waits() {
    for what in ["look", "trip check", "recovery", "release"] {
        let h = due_and_another(what).await;
        let turn = |waiting| Turn {
            waiting,
            used: TURN,
        };
        let set = |waiting| {
            h.b.turns
                .lock()
                .unwrap()
                .insert("sample".into(), turn(waiting))
        };
        set(1);
        h.p.calls.lock().unwrap().clear();
        tokio::select! {
            biased;
            () = h.b.tick_once() => {}
            () = async {
                for _ in 0..1000 {
                    tokio::task::yield_now().await
                }
            } => panic!("the pass does not end"),
        }
        assert_eq!(h.p.calls(), ["tick"], "{what}");
        assert_eq!(h.b.turns.lock().unwrap()["sample"].used, TURN);
        set(0);
        h.b.tick_once().await;
        assert!(!h.runs(1), "{what}");
    }
}

/// A copy can be started by its owner without a record, and be missing in the listing that
/// was asked for before. It is stopped with the others and before the notice.
#[tokio::test(start_paused = true)]
async fn s43_a_start_that_only_the_app_knows_of_is_stopped() {
    for stopped in [false, true] {
        let h = deployed_copies(1).await;
        h.add(1, "zeta");
        h.copy("sample", |c| {
            (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
        });
        h.b.tick_once().await;
        h.sql("DELETE FROM proxied_copies WHERE slug='sample'");
        h.copy("zeta", |c| c.traffic.rx = Some(900_000_001));
        let all = h.p.live.lock().unwrap().clone();
        h.p.live.lock().unwrap().retain(|c| c.slug == "zeta");
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
        let slow = ((1, "zeta"), Duration::from_secs(90));
        h.p.stop_slow.lock().unwrap().extend([slow]);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        tokio::join!(biased; h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            *h.p.live.lock().unwrap() = all;
            let refresh = Duration::from_secs(5);
            let start = h.b.start_proxied_copy("sample", 1);
            assert!(tokio::time::timeout(refresh, start).await.is_err());
            assert!(h.b.is_started(1, "sample"));
            if stopped {
                let stop = h.b.stop_proxied_copy("sample", 1);
                assert!(tokio::time::timeout(Duration::from_secs(2), stop).await.is_err());
            }
        }, async {
            tokio::time::sleep(Duration::from_secs(99)).await;
            assert_eq!(h.cap_notices(), 0);
        });
        let mut order = since(&h, began);
        order.sort();
        let mut want = vec!["stop 1 sample 10", "stop 1 zeta 10"];
        if stopped {
            want[0] = "stop 1 sample 6"
        }
        assert_eq!(order, want);
        assert_eq!((h.runs(1), h.cap_notices()), (false, 1));
    }
}

/// While every service is busy and nothing is stopped, a pass does not wait for any of them.
#[tokio::test(start_paused = true)]
async fn s43_a_pass_gives_up_on_services_that_are_all_busy() {
    let h = capped_copies(2).await;
    h.add(1, "other");
    h.add(2, "zeta");
    let all = ["other", "sample", "zeta"];
    let held = all.map(|slug| h.b.slugs.try_lock(slug).unwrap());
    let began = tokio::time::Instant::now();
    tokio::select! {
        biased;
        () = h.b.tick_once() => {}
        () = async {
            for _ in 0..1000 {
                tokio::task::yield_now().await
            }
        } => panic!("the pass does not end"),
    }
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(since(&h, began).is_empty() && h.runs(1) && h.runs(2));
    drop(held);
    h.b.tick_once().await;
    assert!(!h.runs(1) && !h.runs(2));
    assert_eq!(since(&h, began).len(), 4);
}

/// Two copies are down, on 2 and 3, and the service of a due stop on 1 is busy until the
/// first of them is being started. What the provider is asked for then.
async fn stop_after_a_start(new_period: bool) -> Vec<String> {
    let h = deployed_copies(3).await;
    h.add(1, "zeta");
    h.sql("DELETE FROM proxied_copies WHERE proxy_id=1 AND slug='sample'");
    h.p.live
        .lock()
        .unwrap()
        .retain(|c| c.id != 1 || c.slug == "zeta");
    if new_period {
        for id in [2, 3] {
            h.change(id, |c| c.traffic.rx = Some(900_000_000));
        }
        h.b.tick_once().await;
        assert!(h.runs(1) && !h.runs(2) && !h.runs(3));
        // Past the reset day.
        NOW.set(NOW.get() + 7 * 86_400);
    } else {
        h.b.tick_once().await;
        h.set_down(2);
        h.set_down(3);
    }
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    *h.p.own_takes.lock().unwrap() = Duration::from_secs(5);
    *h.p.start_takes.lock().unwrap() = Duration::from_secs(20);
    h.p.order.lock().unwrap().clear();
    let began = tokio::time::Instant::now();
    let held = h.b.slugs.try_lock("zeta").unwrap();
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        drop(held)
    });
    assert!(!h.runs(1) && h.runs(2) && h.runs(3));
    since(&h, began)
}

/// A service that is free again after a start gets its due stop before the app asks for
/// this machine's IP for the next one.
#[tokio::test(start_paused = true)]
async fn s43_a_due_stop_goes_before_the_own_ip_of_the_next_start() {
    let want = ["auto 2 sample 5", "stop 1 zeta 25", "auto 3 sample 30"];
    assert_eq!(stop_after_a_start(false).await, want);
}

/// The same before the copies of the next proxy that has a new period.
#[tokio::test(start_paused = true)]
async fn s43_a_due_stop_goes_before_the_next_new_period() {
    let want = ["auto 2 sample 5", "stop 1 zeta 25", "auto 3 sample 30"];
    assert_eq!(stop_after_a_start(true).await, want);
}

/// Nothing is kept of a proxy that is deleted after a pass was cut off, or during a stop
/// whose end can not be written then.
#[tokio::test(start_paused = true)]
async fn s43_nothing_is_kept_of_a_deleted_proxy() {
    let h = capped_copies(2).await;
    h.p.live.lock().unwrap().remove(0);
    h.p.stop_hangs.store(true, SeqCst);
    let pass = tokio::time::timeout(Duration::from_secs(30), h.b.tick_once());
    assert!(pass.await.is_err());
    assert!(h.b.untold.lock().unwrap().iter().eq([&2]));
    h.b.owed.lock().unwrap().insert((2, "sample".into()), None);
    h.b.delete_proxy(2).unwrap();
    assert!(h.b.untold.lock().unwrap().is_empty());
    assert!(h.b.owed.lock().unwrap().is_empty());
    // What an open stop writes down only then.
    let late = NOW.get() + 600;
    h.b.owed
        .lock()
        .unwrap()
        .insert((2, "sample".into()), Some(late));
    h.b.tick_once().await;
    assert!(h.b.owed.lock().unwrap().is_empty());
    assert_eq!(h.cap_notices(), 0);
}

/// An owner's change of one service goes on while a cap stops others.
#[tokio::test(start_paused = true)]
async fn s43_a_start_waits_for_no_cap_stop_of_other_services() {
    let h = capped_copies(2).await;
    h.add(2, "zeta");
    h.p.live
        .lock()
        .unwrap()
        .retain(|c| c.id == 1 || c.slug == "zeta");
    h.copy("zeta", |c| {
        c.traffic.rx = Some(0);
        (c.status, c.tunnel_status) = ("exited".into(), "exited".into())
    });
    h.add(1, "other");
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(90);
    let began = tokio::time::Instant::now();
    let ((), started, ()) = tokio::join!(
        h.b.tick_once(),
        async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            h.b.start_proxied_copy("zeta", 2).await
        },
        async {
            tokio::time::sleep(Duration::from_secs(6)).await;
            assert!(h.runs(2) && h.cap_notices() == 0);
        }
    );
    started.unwrap();
    h.b.tick_once().await;
    let mut order = since(&h, began);
    order.sort();
    assert_eq!(order, ["stop 1 other 0", "stop 1 sample 0"]);
    assert!(h.runs(2) && h.cap_notices() == 1);
}

/// The same when a new period starts copies again that an earlier cap stopped.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_goes_before_the_copies_of_a_new_period() {
    let h = deployed_copies(2).await;
    h.change(1, |c| c.traffic.rx = Some(900_000_000));
    h.b.tick_once().await;
    assert!(!h.runs(1));
    tokio::time::sleep(Duration::from_secs(60)).await;
    h.set_down(2);
    h.b.tick_once().await;
    assert!(h.runs(2));
    // Past the reset day.
    NOW.set(1_704_067_200 + 7 * 86_400);
    h.change(2, |c| c.traffic.rx = Some(900_000_001));
    *h.p.start_takes.lock().unwrap() = Duration::from_secs(80);
    h.p.order.lock().unwrap().clear();
    let began = tokio::time::Instant::now();
    h.b.tick_once().await;
    assert_eq!(since(&h, began), ["stop 2 sample 0", "auto 1 sample 0"]);
    assert!(h.runs(1) && !h.runs(2));
    assert_eq!((h.used(1), h.used(2)), (0, 900_000_000));
}

/// A cap that is lifted while the pass stops copies is no reason for a stop or a notice any
/// more. The same for a proxy that is gone.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_lifted_during_the_stops_holds_nothing() {
    for (lifted, gone, notices) in [(1, false, 1), (2, false, 1), (2, true, 1)] {
        let h = capped_copies(2).await;
        *h.p.stop_takes.lock().unwrap() = Duration::from_secs(60);
        let began = tokio::time::Instant::now();
        tokio::join!(h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if gone {
                h.b.delete_proxy(lifted).unwrap();
            } else {
                h.b.reset_proxy_usage(lifted).await.unwrap();
            }
        });
        for _ in 0..3 {
            h.b.tick_once().await;
        }
        let mut order = since(&h, began);
        order.retain(|c| c.contains(&format!(" {lifted} ")));
        let want: &[_] = if lifted == 1 {
            &["stop 1 sample 0", "auto 1 sample 60"]
        } else {
            &[]
        };
        assert_eq!(order, want, "{gone}");
        assert!(h.runs(lifted) && !h.runs(3 - lifted));
        assert_eq!(h.cap_notices(), notices, "{lifted} {gone}");
        assert!(h.b.owed.lock().unwrap().is_empty());
    }
}

/// Nor is anybody told of a proxy that is deleted during its own stops.
#[tokio::test(start_paused = true)]
async fn s43_a_proxy_deleted_during_its_own_stops_is_not_told_of() {
    let h = capped_copies(2).await;
    let mut other = h.p.live.lock().unwrap()[1].clone();
    other.slug = "zzz".into();
    h.p.live.lock().unwrap().push(other);
    h.p.live.lock().unwrap().remove(0);
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(50);
    let began = tokio::time::Instant::now();
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        h.b.delete_proxy(2).unwrap();
    });
    assert_eq!(since(&h, began), ["stop 2 sample 0", "stop 2 zzz 0"]);
    assert_eq!(h.cap_notices(), 0);
}

/// One that is deleted while the pass looks again at a copy that was not running gets no
/// stop after it.
#[tokio::test(start_paused = true)]
async fn s43_a_proxy_deleted_during_a_look_gets_no_stop_after_it() {
    let h = capped_copies(2).await;
    let mut other = h.p.live.lock().unwrap()[1].clone();
    other.slug = "zzz".into();
    (other.status, other.tunnel_status) = ("paused".into(), "exited".into());
    h.p.live.lock().unwrap().push(other);
    h.p.live.lock().unwrap().remove(0);
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(15);
    let began = tokio::time::Instant::now();
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(20)).await;
        h.b.delete_proxy(2).unwrap();
    });
    assert_eq!(since(&h, began), ["stop 2 sample 15"]);
    assert_eq!(h.cap_notices(), 0);
}

/// When the passes got to a copy is forgotten with the copy.
#[tokio::test(start_paused = true)]
async fn s43_nothing_is_kept_of_copies_that_are_gone() {
    let h = fixture();
    for _ in 0..32 {
        let id = h.b.save_proxy(0, &values()).await.unwrap().id;
        let ack = ["account_risk".into()];
        h.b.deploy_proxied_copy("sample", id, &ack).await.unwrap();
        h.p.live.lock().unwrap().push(LiveCopy {
            id,
            slug: "sample".into(),
            status: "running".into(),
            tunnel_status: "running".into(),
            traffic: Traffic {
                tunnel_id: "t1".into(),
                rx: Some(900_000),
                tx: Some(0),
                ..Default::default()
            },
            ..Default::default()
        });
        // Also while its stop is still open.
        let open = id % 2 == 0;
        if open {
            let mut fails = h.p.stop_fails.lock().unwrap();
            fails.insert((id, "sample"), Duration::ZERO);
        }
        h.b.tick_once().await;
        assert!(h.runs(id) == open && h.b.tries.lock().unwrap().len() == 1);
        h.b.remove_proxied_copy("sample", id).await.unwrap();
        assert!(h.b.tries.lock().unwrap().is_empty(), "{id}");
        h.b.delete_proxy(id).unwrap();
        assert!(h.b.unstopped.lock().unwrap().is_empty());
    }
}

/// A notice says what the page says when it goes out, also after an edit during the stops.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_notice_shows_an_edit_during_the_stops() {
    let h = deployed_copies(2).await;
    (1..=2).for_each(|id| h.change(id, |c| c.traffic.rx = Some(900_000_000)));
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(60);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let edit = [("name", "Renamed"), ("cap_gb", "0.95")];
        let edit = edit.map(|(k, v)| (k.into(), v.into())).into();
        h.b.save_proxy(2, &edit).await.unwrap();
    });
    let said = |e| match e {
        AppEvent::Notice { scope, message } if scope == "proxy-cap" => Some(message),
        _ => None,
    };
    let said = h.sink.events().into_iter().filter_map(said);
    let page = h.b.proxy_notifications().into_iter().map(|n| n.message);
    let (said, page) = (said.collect::<Vec<_>>(), page.collect::<Vec<_>>());
    assert!(said[1].contains("Renamed"), "{said:?}");
    assert_eq!(said, page);
}

/// A copy whose watchdog stopped its tunnel is only looked at after its cap stop, and that
/// look gives its proxy no new turn before another one whose cap is reached.
#[tokio::test(start_paused = true)]
async fn s43_a_look_at_a_trip_does_not_change_whose_turn_is_next() {
    for tripped in [true, false] {
        let h = deployed_copies(2).await;
        for id in 3..=7 {
            let mut v = values();
            v.insert("host".into(), format!("other-{id}.net"));
            assert_eq!(h.b.save_proxy(0, &v).await.unwrap().id, id);
        }
        h.change(1, |c| c.traffic.rx = Some(900_000_000));
        h.change(2, |c| c.traffic.rx = Some(900_000_000));
        *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(20);
        let fails = ((1, "sample"), Duration::from_secs(60));
        h.p.stop_fails.lock().unwrap().extend([fails]);
        h.p.order.lock().unwrap().clear();
        let world = async {
            for second in 1..=100_000 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if h.runs(2) {
                    h.change(2, |c| *c.traffic.rx.as_mut().unwrap() += 500_000);
                }
                if second == 5 {
                    h.change(1, |c| {
                        c.tunnel_status = "exited".into();
                        c.tripped = tripped;
                    });
                }
            }
        };
        let order = tokio::select! {
            biased;
            () = world => unreachable!(),
            order = passes_and_deploys(&h, 2, [0, 10, 90, 170, 250], 700) => order,
        };
        let of = |what| order.iter().filter(move |c| c.starts_with(what)).cloned();
        let first = of("stop").take(2).collect::<Vec<_>>();
        assert_eq!(
            first,
            ["stop 1 sample 20", "stop 2 sample 100"],
            "{order:?}"
        );
        assert_eq!(of("deploy").count(), 5);
        assert_eq!(h.used(2), 950_000_000, "{tripped}");
    }
}

/// A pass that is cut off has counted every proxy, so the next one tells of the caps.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_is_told_after_a_pass_that_was_cut_off() {
    let h = capped_copies(2).await;
    h.p.stop_hangs.store(true, SeqCst);
    let pass = tokio::time::timeout(Duration::from_secs(60), h.b.tick_once());
    assert!(pass.await.is_err());
    assert_eq!(h.cap_notices(), 0);
    h.p.stop_hangs.store(false, SeqCst);
    for _ in 0..2 {
        h.b.tick_once().await;
        assert_eq!(h.cap_notices(), 2);
    }
    assert!(!h.runs(1) && !h.runs(2));
}

/// The app looks again before it records what a tunnel's watchdog stopped. No cap waits for
/// that, and a copy that its cap stops too stays down after the cap.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_goes_before_a_look_at_what_the_watchdog_stopped() {
    for tripped in [1, 2] {
        let h = deployed_copies(2).await;
        h.change(1, |c| c.traffic.rx = Some(900_000_000));
        h.change(tripped, |c| {
            c.tripped = true;
            c.tunnel_status = "exited".into();
        });
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(50);
        h.p.order.lock().unwrap().clear();
        let began = tokio::time::Instant::now();
        h.b.tick_once().await;
        assert_eq!(since(&h, began), ["stop 1 sample 50"], "{tripped}");
        let records = h.b.read(|db| db.records(tripped)).unwrap();
        assert!(records[0].tripped && !records[0].capped, "{tripped}");
        h.b.reset_proxy_usage(1).await.unwrap();
        assert_eq!((h.runs(1), h.runs(2)), (tripped == 2, tripped == 1));
    }
}

/// Proxies 1 to `n`, with a running copy each that reaches its cap in the next listing.
async fn capped_copies(n: i64) -> Harness {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    for id in 2..=n + 5 {
        let mut v = values();
        v.insert("host".into(), format!("other-{id}.net"));
        assert_eq!(h.b.save_proxy(0, &v).await.unwrap().id, id);
        if id <= n {
            let mut live = h.p.live.lock().unwrap();
            let mut copy = live[0].clone();
            copy.id = id;
            live.push(copy);
        }
    }
    h.p.order.lock().unwrap().clear();
    h
}
/// The ticker from second 1, and a deploy of the service on five more proxies at `at`. What
/// the provider was asked for until second `end`, as "stop 1 sample 90".
async fn passes_and_deploys(h: &Harness, n: i64, at: [u64; 5], end: u64) -> Vec<String> {
    let began = tokio::time::Instant::now();
    let ack = ["account_risk".to_owned()];
    let deploy = |i: usize| {
        let ack = &ack;
        async move {
            tokio::time::sleep(Duration::from_secs(at[i])).await;
            // One that waited for too long is refused, which is not the subject.
            let _ =
                h.b.deploy_proxied_copy("sample", n + 1 + i as i64, ack)
                    .await;
        }
    };
    let cancel = CancellationToken::new();
    tokio::join!(
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.b.run_ticker(cancel.clone()).await
        },
        async {
            tokio::time::sleep(Duration::from_secs(end)).await;
            cancel.cancel();
        },
        deploy(0),
        deploy(1),
        deploy(2),
        deploy(3),
        deploy(4),
    );
    since(h, began)
}
/// What the provider was asked for, with the seconds since `began`.
fn since(h: &Harness, began: tokio::time::Instant) -> Vec<String> {
    let order = h.p.order.lock().unwrap();
    order
        .iter()
        .map(|(what, id, slug, at)| format!("{what} {id} {slug} {}", (*at - began).as_secs()))
        .collect()
}

/// A turn of the app is long enough for the caps of several proxies that share a service,
/// although changes of it wait one behind the other.
#[tokio::test(start_paused = true)]
async fn s43_all_caps_of_a_service_are_held_in_one_turn() {
    for (takes, stops, next) in [(0, [90; 4], 90), (10, [90, 100, 110, 120], 130)] {
        let h = capped_copies(4).await;
        *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(90);
        *h.p.stop_takes.lock().unwrap() = Duration::from_secs(takes);
        let order = passes_and_deploys(&h, 4, [0, 40, 130, 220, 9999], 700).await;
        let mut want = vec!["deploy 5 sample 0".to_owned()];
        want.extend(
            (1..)
                .zip(stops)
                .map(|(id, at)| format!("stop {id} sample {at}")),
        );
        want.push(format!("deploy 6 sample {next}"));
        assert_eq!(order[..6], want, "{takes}: {order:?}");
        assert_eq!(order.iter().filter(|c| c.starts_with("stop")).count(), 4);
    }
}

/// A proxy whose stop fails at once uses up no turn of the others.
#[tokio::test(start_paused = true)]
async fn s43_a_stop_that_fails_keeps_no_other_cap_out() {
    let h = capped_copies(2).await;
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(90);
    h.p.stop_fails
        .lock()
        .unwrap()
        .insert((1, "sample"), Duration::ZERO);
    let order = passes_and_deploys(&h, 2, [0, 40, 130, 220, 9999], 700).await;
    let stop = order.iter().find(|c| c.starts_with("stop 2"));
    assert_eq!(stop.unwrap(), "stop 2 sample 90", "{order:?}");
}

/// A copy whose stop hangs has one turn, and the next one is for the others: also when the
/// passes do get to a second copy of the other proxy each time, or when they once did not
/// get to a second copy of its own.
#[tokio::test(start_paused = true)]
async fn s43_a_stop_that_hangs_does_not_take_every_turn() {
    for second in [0, 1, 2] {
        let h = capped_copies(2).await;
        *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(20);
        h.p.stop_fails.lock().unwrap().insert((1, "sample"), HANGS);
        if second > 0 {
            let mut live = h.p.live.lock().unwrap();
            let mut copy = live[second - 1].clone();
            copy.slug = "other".into();
            live.push(copy);
            let mut fails = h.p.stop_fails.lock().unwrap();
            fails.insert((2, "other"), Duration::ZERO);
        }
        let busy = (second == 1).then(|| h.b.slugs.try_lock("other").unwrap());
        let (order, ()) = tokio::join!(
            passes_and_deploys(&h, 2, [0, 10, 50, 100, 150], 900),
            async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(busy);
            }
        );
        // Which of the deploys that wait is next is not the subject.
        let sample = order.iter().filter(|c| c.contains("sample"));
        let sample = sample.map(|c| match c.split_once(" sample ") {
            Some((what, at)) if what.starts_with("deploy") => format!("deploy {at}"),
            _ => c.clone(),
        });
        let want = [
            "deploy 0",
            "stop 1 sample 20",
            "deploy 140",
            "stop 2 sample 160",
        ];
        assert_eq!(
            sample.take(4).collect::<Vec<_>>(),
            want,
            "{second}: {order:?}"
        );
    }
}

/// The same when a listing misses the copy whose stop hangs, and it has no record.
#[tokio::test(start_paused = true)]
async fn s43_a_copy_missing_in_one_listing_keeps_its_place() {
    let h = capped_copies(2).await;
    h.sql("DELETE FROM proxied_copies");
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(20);
    h.p.stop_fails.lock().unwrap().insert((1, "sample"), HANGS);
    let (order, ()) = tokio::join!(
        passes_and_deploys(&h, 2, [0, 10, 150, 290, 430], 600),
        async {
            tokio::time::sleep(Duration::from_secs(130)).await;
            let first = h.p.live.lock().unwrap().remove(0);
            assert_eq!(first.id, 1);
            tokio::time::sleep(Duration::from_secs(15)).await;
            h.p.live.lock().unwrap().insert(0, first);
        }
    );
    let want = [
        "deploy 3 sample 0",
        "stop 1 sample 20",
        "deploy 4 sample 140",
        "stop 2 sample 160",
    ];
    assert_eq!(order[..4], want, "{order:?}");
}

/// The same for the copies that the app starts again.
#[tokio::test(start_paused = true)]
async fn s43_a_start_that_hangs_does_not_take_every_turn() {
    let h = deployed_copies(2).await;
    for id in 3..=7 {
        let mut v = values();
        v.insert("host".into(), format!("other-{id}.net"));
        assert_eq!(h.b.save_proxy(0, &v).await.unwrap().id, id);
    }
    (1..=2).for_each(|id| h.set_down(id));
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(20);
    *h.p.start_hangs_for.lock().unwrap() = Some(1);
    h.p.order.lock().unwrap().clear();
    let order = passes_and_deploys(&h, 2, [0, 10, 50, 100, 150], 900).await;
    let auto = order.iter().filter(|c| c.starts_with("auto"));
    let want = ["auto 1 sample 20", "auto 2 sample 190"];
    assert_eq!(auto.take(2).collect::<Vec<_>>(), want, "{order:?}");
}

/// Whoever waits gets the service within the time that a change waits at least, whatever
/// the app begins on its own meanwhile, also when all of it takes as long as it may.
#[tokio::test(start_paused = true)]
async fn s43_the_app_ends_its_turn_before_a_wait_does() {
    // The stop timeout, and what a change waits at least on top of it.
    let room = 300 + 180;
    for (what, at_least) in [("stops", 380), ("a start", 460), ("a look", 40)] {
        let h = capped_copies(3).await;
        let mut s = service();
        s.docker.stop_timeout = 300;
        h.b.catalog.set_custom(vec![s]);
        let ack = ["account_risk".to_owned()];
        if what == "a start" {
            for c in h.p.live.lock().unwrap().iter_mut() {
                c.traffic.rx = Some(1);
            }
            h.b.deploy_proxied_copy("sample", 2, &ack).await.unwrap();
            for c in h.p.live.lock().unwrap().iter_mut() {
                if c.id == 1 {
                    c.traffic.rx = Some(900_000);
                    continue;
                }
                (c.status, c.tunnel_status) = ("exited".into(), "exited".into());
            }
            h.p.start_hangs.store(true, SeqCst);
            h.p.stop_fails
                .lock()
                .unwrap()
                .insert((1, "sample"), Duration::from_secs(44));
        } else {
            let first = if what == "stops" {
                HANGS
            } else {
                Duration::from_secs(40)
            };
            let mut fails = h.p.stop_fails.lock().unwrap();
            fails.extend([
                ((1, "sample"), first),
                ((2, "sample"), HANGS),
                ((3, "sample"), HANGS),
            ]);
        }
        if what == "a look" {
            *h.p.status_takes.lock().unwrap() = Duration::from_secs(59);
            for c in h.p.live.lock().unwrap().iter_mut().skip(1) {
                (c.status, c.tunnel_status) = ("paused".into(), "paused".into());
            }
        }
        h.p.calls.lock().unwrap().clear();
        let cancel = CancellationToken::new();
        tokio::join!(h.b.run_ticker(cancel.clone()), async {
            let stop = async {
                while !h.p.calls().contains(&"stop".to_owned()) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let stop = tokio::time::timeout(Duration::from_secs(600), stop).await;
            stop.expect(what);
            let began = tokio::time::Instant::now();
            let hold = h.b.hold("sample").await;
            let took = began.elapsed().as_secs();
            assert!(hold.is_ok() && took < room, "{what}: {took}");
            assert!(took >= at_least, "{what}: {took}");
            cancel.cancel();
        });
    }
}

/// Someone who waited and went away, or whose time ran out, keeps no pass from its turn.
#[tokio::test(start_paused = true)]
async fn s43_a_wait_that_ended_blocks_no_pass() {
    for secs in [5, 3600] {
        let h = deployed().await;
        h.pair("exited", "exited");
        h.p.live.lock().unwrap()[0].app_starts = true;
        // The app has used up its turn, so whoever waits is next.
        let turn = h.b.try_hold("sample", TURN).unwrap();
        tokio::time::sleep(TURN).await;
        drop(turn);
        let hold = h.b.slugs.try_lock("sample").unwrap();
        let waits = async {
            let stop = h.b.stop_proxied_copy("sample", 1);
            tokio::time::timeout(Duration::from_secs(secs), stop).await
        };
        let ((), stopped) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert!(h.b.try_hold("sample", TURN).is_none());
            },
            waits
        );
        assert_eq!(stopped.is_err(), secs == 5);
        drop(hold);
        h.b.tick_once().await;
        assert!(h.up(), "{secs}");
    }
}

/// Whoever lifts a cap waits as long as after a reset, and what is left is done later.
#[tokio::test(start_paused = true)]
async fn s33_a_save_that_lifts_a_cap_ends_in_time() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    h.b.tick_once().await;
    let mut s = service();
    s.docker.stop_timeout = 300;
    h.b.catalog.set_custom(vec![s]);
    *h.p.start_takes.lock().unwrap() = Duration::from_secs(3600);
    let more = [("cap_gb".into(), "50".into())].into();
    let save = tokio::time::timeout(Duration::from_secs(241), h.b.save_proxy(1, &more));
    save.await.expect("still waiting").unwrap_err();
    assert!(h.capped() && h.b.proxy_notifications().is_empty());
    *h.p.start_takes.lock().unwrap() = Duration::ZERO;
    h.pair("exited", "exited");
    h.b.tick_once().await;
    assert!(h.up() && !h.capped());
}

/// A proxy that cannot be read hides nothing about the others, and it can be deleted.
#[tokio::test]
async fn s43_an_unreadable_proxy_hides_no_other() {
    for broken in ["value='x'", "state='{'", "value=x'FF'"] {
        let h = deployed().await;
        let mut v = values();
        v.insert("rotating".into(), "true".into());
        v.insert("host".into(), "other.net".into());
        h.b.save_proxy(0, &v).await.unwrap();
        v.insert("host".into(), "third.net".into());
        h.b.save_proxy(0, &v).await.unwrap();
        let mut other = h.p.live.lock().unwrap()[0].clone();
        other.id = 2;
        h.p.live.lock().unwrap().push(other);
        h.b.tick_once().await;
        let ack = ["account_risk".into()];
        let deploy = || h.b.deploy_proxied_copy("sample", 1, &ack);
        let warning = deploy().await.unwrap().warning;
        h.sql(&format!("UPDATE proxies SET {broken} WHERE id=3"));
        assert_eq!(deploy().await.unwrap().warning, warning, "{broken}");
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
        assert!(!h.b.proxy_notifications().is_empty(), "{broken}");
        h.b.delete_proxy(3).unwrap();
        assert!(h.b.delete_proxy(3).unwrap_err().contains("no such proxy"));
    }
}

/// The mark of the cap says that a reset brings the copy back, so one that its owner or
/// its watchdog stopped never has it.
#[tokio::test]
async fn s43_the_cap_marks_no_copy_of_its_owner_or_watchdog() {
    for by in ["owner", "watchdog", "owner after the cap"] {
        let h = deployed().await;
        let over = || h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        if by == "watchdog" {
            h.sql("UPDATE proxied_copies SET tripped=1");
        } else {
            if by == "owner after the cap" {
                over();
                h.b.tick_once().await;
                assert!(h.capped());
            }
            h.p.fail.store(true, SeqCst);
            h.b.stop_proxied_copy("sample", 1).await.unwrap_err();
            h.p.fail.store(false, SeqCst);
        }
        over();
        h.b.tick_once().await;
        assert!(!h.up() && !h.capped(), "{by}");
        h.b.reset_proxy_usage(1).await.unwrap();
        assert!(!h.up());
        let v = h.b.get_proxies_state().unwrap().proxies.remove(0);
        assert!(!v.copies[0].stopped_by_cap, "{by}");
    }
}

/// What is known of stops without an answer lasts as long as one can still take effect:
/// not after the answer, and through every fault before it.
#[tokio::test(start_paused = true)]
async fn s43_only_a_stop_without_an_answer_is_watched() {
    let watched = |h: &Harness| h.b.read(|db| db.load(1)).unwrap().1.stops_until;
    let owed = |h: &Harness| h.b.owed.lock().unwrap().clone();
    let over = |h: &Harness| {
        h.pair("running", "running");
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    };
    // The store takes changes again before the answer.
    async fn stop_with_a_fault(h: &Harness) {
        h.records_change(false);
        *h.p.stop_takes.lock().unwrap() = Duration::from_secs(5);
        tokio::join!(h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.records_change(true);
        });
    }
    let h = deployed().await;
    over(&h);
    stop_with_a_fault(&h).await;
    assert!(h.capped() && watched(&h).is_empty());
    assert!(owed(&h).is_empty(), "{:?}", owed(&h));

    // One before it is still on its way, in the store or only in memory.
    for stored in [true, false] {
        let h = deployed().await;
        if !stored {
            h.records_change(false);
        }
        h.unanswered_stop().await;
        let first = NOW.get() + 240;
        NOW.set(NOW.get() + 60);
        over(&h);
        if !stored {
            h.records_change(true);
        }
        stop_with_a_fault(&h).await;
        assert!(h.capped());
        let left = watched(&h);
        assert_eq!(left.values().collect::<Vec<_>>(), [&first], "{stored}");
        assert!(owed(&h).is_empty());
        // Nothing of a removed copy stays.
        h.b.remove_proxied_copy("sample", 1).await.unwrap();
        assert!(watched(&h).is_empty());
    }

    // The answer came, but could not be written.
    let h = deployed().await;
    h.records_change(false);
    over(&h);
    h.b.tick_once().await;
    assert_eq!(owed(&h).len(), 1);
    h.records_change(true);
    h.b.tick_once().await;
    assert!(h.capped() && owed(&h).is_empty());
    assert!(watched(&h).is_empty(), "{:?}", watched(&h));
}

/// Every copy that the engine lists is looked at again at the crossing, also one without a
/// record and when the records cannot be read.
#[tokio::test(start_paused = true)]
async fn s43_a_listed_copy_without_a_record_is_not_called_stopped() {
    for broken in [
        "DELETE FROM proxied_copies",
        "UPDATE proxied_copies SET stopped_by_owner='?'",
    ] {
        let h = deployed().await;
        h.sql(broken);
        h.pair("exited", "exited");
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.p.stop_hangs.store(true, SeqCst);
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
        tokio::join!(h.b.tick_once(), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.pair("running", "running");
        });
        assert!(h.p.calls().contains(&"stop".to_owned()), "{broken}");
        assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
    }
}

/// What was allowed before a wait can be refused after it.
#[tokio::test(start_paused = true)]
async fn s43_a_copy_is_checked_right_before_it_starts() {
    for deploy in [false, true] {
        let h = deployed().await;
        *h.p.own_takes.lock().unwrap() = Duration::from_secs(5);
        let change = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut s = service();
            s.docker.fence_gated = true;
            h.b.catalog.set_custom(vec![s]);
        };
        let ack = ["account_risk".into()];
        let said = if deploy {
            let (r, ()) = tokio::join!(h.b.deploy_proxied_copy("sample", 1, &ack), change);
            r.map(|_| ())
        } else {
            tokio::join!(h.b.start_proxied_copy("sample", 1), change).0
        };
        assert!(said.unwrap_err().contains("LAN fence"), "{deploy}");
        let calls = h.p.calls();
        assert!(!calls.iter().any(|c| c == "start" || c == "deploy"));
    }
    // The cap is reached during the wait.
    let h = deployed().await;
    *h.p.own_takes.lock().unwrap() = Duration::from_secs(5);
    let (said, ()) = tokio::join!(h.b.start_proxied_copy("sample", 1), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
        h.b.tick_once().await;
    });
    assert!(said.unwrap_err().contains("reached"));
    assert!(!h.p.calls().contains(&"start".to_owned()));
}

/// A start can end while a listing is on its way, so what that says is down is looked at
/// again before it is called stopped.
#[tokio::test(start_paused = true)]
async fn s43_a_start_during_a_listing_is_not_called_stopped() {
    let said = |h: &Harness| {
        let notice = |e| match e {
            AppEvent::Notice { scope, message } if scope == "proxy-cap" => Some(message),
            _ => None,
        };
        h.sink
            .events()
            .into_iter()
            .filter_map(notice)
            .collect::<Vec<_>>()
    };
    let h = deployed().await;
    h.pair("exited", "exited");
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    let ((), started) = tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.p.stop_hangs.store(true, SeqCst);
        tokio::time::timeout(Duration::from_secs(25), h.b.start_proxied_copy("sample", 1)).await
    });
    assert!(started.is_err(), "its refresh waits for the pass");
    assert!(h.p.calls().contains(&"stop".to_owned()));
    assert!(!cap_notice(&h).contains("Stopped"), "{}", cap_notice(&h));
    assert_eq!(said(&h).len(), 1);
    assert!(!said(&h)[0].contains("Stopped"), "{:?}", said(&h));

    // Without that look it stays open.
    let h = deployed().await;
    h.pair("exited", "exited");
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.p.status_fails.store(true, SeqCst);
    });
    assert!(!said(&h)[0].contains("Stopped"), "{:?}", said(&h));
    h.p.status_fails.store(false, SeqCst);
    h.b.tick_once().await;
    assert!(cap_notice(&h).starts_with("Stopped"));
    assert!(!h.p.calls().contains(&"stop".to_owned()) && !h.capped());
}

/// An engine that never answers keeps neither the service nor the minute pass: a stop and
/// a removal end as not confirmed, the next caller has its turn, and so has the sweep.
#[tokio::test(start_paused = true)]
async fn s43_an_engine_that_never_answers_holds_nothing_forever() {
    let hour = Duration::from_secs(3600);
    let h = deployed().await;
    h.p.stop_hangs.store(true, SeqCst);
    let both = async {
        tokio::join!(
            h.b.stop_proxied_copy("sample", 1),
            h.b.remove_proxied_copy("sample", 1)
        )
    };
    let (stop, remove) = tokio::time::timeout(hour, both)
        .await
        .expect("still waiting");
    for said in [stop.unwrap_err(), remove.unwrap_err()] {
        assert!(said.contains("not confirmed"), "{said}");
    }
    assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
    assert!(h.b.slugs.try_lock("sample").is_ok());

    // Another change that never ends is not waited for forever either.
    let hold = h.b.slugs.try_lock("sample").unwrap();
    let stop = tokio::time::timeout(hour, h.b.stop_proxied_copy("sample", 1));
    stop.await.expect("still waiting").unwrap_err();
    drop(hold);

    h.p.stop_hangs.store(false, SeqCst);
    h.p.status_hangs.store(true, SeqCst);
    *h.p.sweep.lock().unwrap() = Sweep::Clean;
    let stop = tokio::time::timeout(hour, h.b.stop_proxied_copy("sample", 1));
    stop.await.expect("still waiting").unwrap();
    let cancel = CancellationToken::new();
    let _ = tokio::time::timeout(hour, h.b.run_ticker(cancel)).await;
    assert!(h.p.sweeps.load(SeqCst) > 10, "{}", h.p.sweeps.load(SeqCst));
}

/// Two proxies with a copy each, where all that fails says the login of the second one.
async fn one_fails_with_the_login_of_two() -> Harness {
    let h = deployed_copies(2).await;
    let mut v = values();
    v.insert("host".into(), "other-2.net".into());
    v.insert("cap_gb".into(), "1".into());
    v.insert("username".into(), OTHER[..2].join(" "));
    v.insert("password".into(), OTHER[2..].join("+"));
    h.b.save_proxy(2, &v).await.unwrap();
    h.b.start_proxied_copy("sample", 2).await.unwrap();
    *h.p.says.lock().unwrap() = format!(
        "engine said {} and {}",
        OTHER[..2].join("%20"),
        OTHER[2..].join("+")
    );
    h
}
const OTHER: [&str; 4] = ["north", "wind", "tea", "blue"];

/// What the engine says about one copy can name another, so no text that is shown, stored
/// or handed back has the login of any proxy.
#[tokio::test(start_paused = true)]
async fn no_error_carries_the_login_of_another_proxy() {
    let mut texts: Vec<(&str, String)> = vec![];
    let notified = |h: &Harness| h.b.proxy_notifications().remove(0).message;

    let h = one_fails_with_the_login_of_two().await;
    h.p.fail.store(true, SeqCst);
    texts.push(("test", h.b.test_proxy(1).await.unwrap_err()));
    texts.push(("log of the test", h.p.logged.lock().unwrap().clone()));
    let state = h.b.read(|db| db.load(1)).unwrap().1;
    texts.push(("stored test", state.last_test.unwrap().error));
    let start = h.b.start_proxied_copy("sample", 1).await;
    texts.push(("start", start.unwrap_err()));
    let stop = h.b.stop_proxied_copy("sample", 1).await;
    texts.push(("stop", stop.unwrap_err()));
    let remove = h.b.remove_proxied_copy("sample", 1).await;
    texts.push(("removal", remove.unwrap_err()));

    let h = one_fails_with_the_login_of_two().await;
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.p.fail.store(true, SeqCst);
    h.b.tick_once().await;
    texts.push(("cap stop", notified(&h)));

    let h = one_fails_with_the_login_of_two().await;
    h.set_down(1);
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.p.look_fails.store(true, SeqCst);
    h.b.tick_once().await;
    texts.push(("look", notified(&h)));

    let r = h.b.read(|db| db.records(1)).unwrap().remove(0);
    let held = h.b.try_hold("sample", TURN).unwrap();
    let recovery = h.b.recover(&*h.p, &r, None, false, held).await;
    texts.push(("recovery", recovery.unwrap_err()));

    let h = one_fails_with_the_login_of_two().await;
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.b.tick_once().await;
    h.p.fail.store(true, SeqCst);
    assert!(h.b.reset_proxy_usage(1).await.unwrap().is_empty());
    let sql = "SELECT detail FROM runtime_events WHERE event='proxied_start_error'";
    let event =
        h.b.app
            .with_store(|s| s.connection().query_row(sql, [], |r| r.get(0)));
    texts.push(("start by the app", event.unwrap().unwrap()));

    let cancel = CancellationToken::new();
    tokio::join!(h.b.run_ticker(cancel.clone()), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel()
    });
    let swept = h.sink.events().into_iter().find_map(|e| match e {
        AppEvent::Error { scope, error } if scope == "proxy-test" => Some(error),
        _ => None,
    });
    texts.push(("test tunnels", swept.unwrap()));

    assert_eq!(texts.len(), 11);
    // Every text did arrive, and none has a word of the login.
    assert!(texts.iter().all(|t| t.1.contains("engine said")));
    let leaks = |t: &&(&str, String)| OTHER.iter().any(|w| t.1.contains(w));
    let leaks = texts.iter().filter(leaks).map(|t| t.0).collect::<Vec<_>>();
    assert!(leaks.is_empty(), "{leaks:?}");
}

/// What was asked before an edit can name the login from then, so nothing of it is shown.
#[tokio::test(start_paused = true)]
async fn no_error_carries_the_login_from_before_an_edit() {
    let h = one_fails_with_the_login_of_two().await;
    h.b.remove_proxied_copy("sample", 2).await.unwrap();
    h.p.fail.store(true, SeqCst);
    *h.p.test_takes.lock().unwrap() = Duration::from_secs(5);
    let (tested, _) = tokio::join!(h.b.test_proxy(2), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut v = values();
        v.insert("host".into(), "other-2.net".into());
        h.b.save_proxy(2, &v).await.unwrap()
    });
    let said = tested.unwrap_err();
    let hidden = "Message hidden, it could show a login: a proxy was changed meanwhile.";
    assert!(said.ends_with(hidden), "{said}");
    let shown = h.p.logged.lock().unwrap().clone();
    assert_eq!(shown, "engine said *** and ***");
}

/// The same for a stop and a removal, and for a proxy that is deleted meanwhile.
#[tokio::test(start_paused = true)]
async fn no_failed_stop_carries_the_login_from_before_an_edit() {
    let mut texts = vec![];
    for (remove, delete) in [(false, false), (true, false), (false, true), (true, true)] {
        let h = one_fails_with_the_login_of_two().await;
        h.p.fail.store(true, SeqCst);
        *h.p.stop_takes.lock().unwrap() = Duration::from_secs(5);
        let (ended, _) = tokio::join!(
            async {
                if remove {
                    h.b.remove_proxied_copy("sample", 2).await
                } else {
                    h.b.stop_proxied_copy("sample", 2).await
                }
            },
            async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut v = values();
                v.insert("host".into(), "other-2.net".into());
                h.b.save_proxy(2, &v).await.unwrap();
                if delete {
                    let sql = "DELETE FROM proxies WHERE id=2";
                    h.b.app
                        .with_store(|s| s.connection().execute(sql, []))
                        .unwrap()
                        .unwrap();
                }
            }
        );
        texts.push(ended.unwrap_err());
    }
    let hidden = "Message hidden, it could show a login: sample is not known to have been started since the last edit of proxy 2.";
    let changed = "Message hidden, it could show a login: a proxy was changed meanwhile.";
    assert_eq!(texts, [hidden, hidden, changed, changed]);
}

/// Without the stored proxies nobody knows which logins a text has, so nothing of it is
/// shown. A proxy that is not there is another case, and is named.
#[tokio::test(start_paused = true)]
async fn an_error_is_hidden_when_the_proxies_cannot_be_read() {
    let h = one_fails_with_the_login_of_two().await;
    h.p.fail.store(true, SeqCst);
    let missing = "no such proxy";
    assert_eq!(
        h.b.stop_proxied_copy("sample", 9).await.unwrap_err(),
        missing
    );
    assert_eq!(
        h.b.remove_proxied_copy("sample", 9).await.unwrap_err(),
        missing
    );

    let before = h.b.logins();
    let e = ProxyError::Failed(h.p.said(""));
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(5);
    let (removed, _) = tokio::join!(h.b.remove_proxied_copy("sample", 1), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let away = "ALTER TABLE proxies RENAME TO away";
        h.b.app
            .with_store(|s| s.connection().execute(away, []))
            .unwrap()
            .unwrap()
    });
    let texts = [
        removed.unwrap_err(),
        h.b.stop_proxied_copy("sample", 1).await.unwrap_err(),
        h.b.clean(&h.b.logins(), &e),
        h.b.clean(&before, &e),
    ];
    let hidden =
        "Message hidden, it could show a login: the stored proxies cannot be read.".to_owned();
    assert_eq!(texts, [&hidden; 4].map(String::clone));
}

/// A proxy with a state that cannot be read still says its login. One that cannot be read
/// itself does not, so the text is hidden and names it by its number.
#[tokio::test]
async fn an_error_never_shows_the_login_of_a_proxy_that_cannot_be_read() {
    for (broken, shown) in [
        ("state='{'", true),
        ("value='x'", false),
        ("value=x'FF'", false),
    ] {
        let h = one_fails_with_the_login_of_two().await;
        h.b.remove_proxied_copy("sample", 2).await.unwrap();
        h.sql(&format!("UPDATE proxies SET {broken} WHERE id=2"));
        h.p.fail.store(true, SeqCst);
        let said = h.b.stop_proxied_copy("sample", 1).await.unwrap_err();
        let want = if shown {
            "engine said *** and ***"
        } else {
            "Message hidden, it could show a login: proxy 2 cannot be read."
        };
        assert_eq!(said, want, "{broken}");
    }
}

/// A copy runs with the login from before an edit until it is started again, and what fails
/// for any other proxy can name it. A start that fails changes nothing about that.
#[tokio::test]
async fn an_error_is_hidden_while_a_copy_has_the_login_from_before_an_edit() {
    let h = one_fails_with_the_login_of_two().await;
    let stop = async || {
        h.p.fail.store(true, SeqCst);
        let said = h.b.stop_proxied_copy("sample", 1).await.unwrap_err();
        h.p.fail.store(false, SeqCst);
        said
    };
    assert_eq!(stop().await, "engine said *** and ***");
    let mut v = values();
    v.insert("host".into(), "other-2.net".into());
    h.b.save_proxy(2, &v).await.unwrap();
    let hidden = "Message hidden, it could show a login: sample is not known to have been started since the last edit of proxy 2.";
    assert_eq!(stop().await, hidden);
    h.p.fail.store(true, SeqCst);
    let start = h.b.start_proxied_copy("sample", 2).await;
    assert_eq!(start.unwrap_err(), hidden);
    assert_eq!(stop().await, hidden);
    h.b.start_proxied_copy("sample", 2).await.unwrap();
    // Nothing has the old login any more, so it is a text like any other.
    assert!(stop().await.starts_with("engine said"));
    // It is not known what a copy without an entry was given.
    h.sql("UPDATE proxies SET state='' WHERE id=2");
    assert_eq!(stop().await, hidden);
}

/// The provider has the settings of the service during a deploy, so nothing of its text
/// is passed on.
#[tokio::test]
async fn s38_a_failed_deploy_never_repeats_the_provider() {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    h.p.fail.store(true, SeqCst);
    *h.p.says.lock().unwrap() = "service rejected marker-value".into();
    for not_created in [false, true] {
        h.p.not_created.store(not_created, SeqCst);
        let said =
            h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
                .await;
        let stored: String = h.b.app
            .with_store(|s| {
                let sql = "SELECT detail FROM runtime_events WHERE event='proxied_deploy_error' ORDER BY id DESC LIMIT 1";
                s.connection().query_row(sql, [], |r| r.get(0))
            })
            .unwrap()
            .unwrap();
        let said = said.unwrap_err();
        assert!(
            !said.contains("marker") && !stored.contains("marker"),
            "{said} {stored}"
        );
        assert!(said.contains("could not be deployed"));
        assert_eq!(said, stored);
    }
}

#[test]
fn a_refused_tunnel_image_is_not_repeated() {
    for image in [
        "https://user:synthetic@registry.invalid/image:1",
        "synthetic/image:latest",
    ] {
        let said = tunnel_image(image).unwrap_err();
        assert!(
            said.contains("CASHPILOT_TUNNEL_IMAGE") && !said.contains("synthetic"),
            "{said}"
        );
    }
}

/// The fence would stop such a copy at every pass, so none is made and none is started.
#[tokio::test]
async fn a_service_that_needs_the_fence_gets_no_copy() {
    let h = deployed().await;
    let mut s = service();
    s.docker.fence_gated = true;
    s.docker.cap_add = vec!["NET_ADMIN".into()];
    s.docker.devices = vec!["/dev/net/tun".into()];
    s.docker.udp_port_range = Some(Default::default());
    h.b.catalog.set_custom(vec![s]);
    let row = h.b.get_proxies_state().unwrap().candidates.remove(0);
    assert!(row.refusal.contains("LAN fence"), "{}", row.refusal);
    let said = h.b.deploy_proxied_copy("sample", 1, &row.needs).await;
    assert_eq!(said.unwrap_err(), row.refusal);
    // Nor one that is there already, with everything agreed to.
    h.b.app
        .with_store(|s| {
            s.connection().execute(
                "UPDATE proxied_copies SET acknowledged=?",
                [row.needs.join(",")],
            )
        })
        .unwrap()
        .unwrap();
    h.p.live.lock().unwrap()[0].tunnel_status = "exited".into();
    h.b.tick_once().await;
    assert_eq!(
        h.b.start_proxied_copy("sample", 1).await.unwrap_err(),
        row.refusal
    );
    // Nor one whose record is gone. It can still be stopped and removed.
    h.b.app
        .with_store(|s| s.connection().execute("DELETE FROM proxied_copies", []))
        .unwrap()
        .unwrap();
    let said = h.b.start_proxied_copy("sample", 1).await;
    assert_eq!(said.unwrap_err(), row.refusal);
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    let calls = h.p.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c == "auto" || c == "start" || c == "deploy"),
        "{calls:?}"
    );
}

/// A test whose proxy was deleted, or whose result cannot be written, is no success.
#[tokio::test(start_paused = true)]
async fn s37_a_result_that_is_not_saved_is_no_success() {
    for (fails, delete) in [(false, true), (true, true), (false, false)] {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        *h.p.test_takes.lock().unwrap() = Duration::from_secs(30);
        h.p.fail.store(fails, SeqCst);
        *h.p.says.lock().unwrap() = "the tunnel stays".into();
        let (tested, ()) = tokio::join!(h.b.test_proxy(1), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if delete {
                return h.b.delete_proxy(1).unwrap();
            }
            h.b.app
                .with_store(|s| s.connection().execute_batch("CREATE TRIGGER full BEFORE UPDATE ON proxies BEGIN SELECT RAISE(ABORT,'blocked'); END;"))
                .unwrap()
                .unwrap();
        });
        let said = tested.unwrap_err();
        assert!(said.contains("could not be saved"), "{said}");
        assert_eq!(said.contains("Message hidden"), fails, "{said}");
    }
}

/// A sweep that does not end in its minute is said once, and again only after one that
/// left nothing behind.
#[tokio::test(start_paused = true)]
async fn s43_a_sweep_that_runs_out_of_time_is_said_once() {
    let h = fixture();
    let b = Arc::new(h.b);
    let cancel = CancellationToken::new();
    *h.p.sweep.lock().unwrap() = Sweep::Hangs;
    let job = tokio::spawn({
        let (b, c) = (b.clone(), cancel.clone());
        async move { b.run_ticker(c).await }
    });
    let said = || {
        h.sink
            .events()
            .into_iter()
            .filter_map(|e| match e {
                AppEvent::Error { scope, error } if scope == "proxy-test" => Some(error),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let pass = |sweep| {
        *h.p.sweep.lock().unwrap() = sweep;
        tokio::time::sleep(Duration::from_secs(185))
    };
    tokio::time::sleep(Duration::from_secs(125)).await;
    assert!(h.p.sweeps.load(SeqCst) >= 2);
    assert_eq!(said().len(), 1, "{:?}", said());
    assert!(said()[0].contains("may still hold a proxy login"));
    // The tunnels that stay are named once. A slow pass after that has no news, and one
    // that only waits for a tunnel is no recovery.
    for sweep in [
        Sweep::Stays,
        Sweep::Hangs,
        Sweep::Waits,
        Sweep::Unchecked,
        Sweep::Stays,
    ] {
        pass(sweep).await;
        assert_eq!(said().len(), 2, "{:?}", said());
    }
    assert_eq!(said()[1], "a test tunnel stays");
    pass(Sweep::Clean).await;
    pass(Sweep::Hangs).await;
    assert_eq!(said().len(), 3, "{:?}", said());
    cancel.cancel();
    job.await.unwrap();
}

impl Harness {
    /// Whether what is counted for proxy 1 can be saved.
    fn saves(&self, can: bool) {
        self.sql(if can {
            "DROP TRIGGER stuck"
        } else {
            "CREATE TRIGGER stuck BEFORE UPDATE ON proxies WHEN OLD.id=1 BEGIN SELECT RAISE(ABORT,'blocked'); END"
        });
    }
    fn count_errors(&self) -> Vec<String> {
        let said = |e| match e {
            AppEvent::Error { scope, error } if scope == "proxy-count" => Some(error),
            _ => None,
        };
        self.sink.events().into_iter().filter_map(said).collect()
    }
}

const UNSAVED: &str = "Stopped: its data use could not be saved.";
/// Proxies 1 and 2 with a limit and 3 without one, each with a copy that was counted once.
async fn limited_and_not() -> Harness {
    let h = deployed_copies(3).await;
    h.edit(3, "cap_gb", "");
    h.edit(3, "reset_day", "");
    h.b.tick_once().await;
    h.p.calls.lock().unwrap().clear();
    h
}
impl Harness {
    fn edit(&self, id: i64, field: &str, value: &str) {
        let v = [(field.into(), value.into())].into();
        let today = crate::ledger::Date::from_unix(NOW.get());
        self.b.write(|db| db.save(id, &v, today)).unwrap();
    }
    fn state(&self, id: i64) -> crate::ledger::State {
        self.b.read(|db| db.load(id)).unwrap().1
    }
    fn reason(&self, id: i64) -> String {
        let all = self.b.get_proxies_state().unwrap().proxies;
        let one = all.into_iter().find(|p| p.id == id).unwrap();
        one.copies[0].stopped_reason.clone()
    }
    fn said(&self, what: &str) -> usize {
        self.p.calls().iter().filter(|c| *c == what).count()
    }
}

/// What cannot be counted can go over its limit, so it is stopped until it can be saved
/// again. That is no cap: nothing is marked, and the copy comes back by itself, also one
/// that Docker and not the app starts after a crash.
#[tokio::test(start_paused = true)]
async fn s43_a_proxy_whose_use_cannot_be_saved_is_stopped() {
    let h = limited_and_not().await;
    h.change(2, |c| c.app_starts = false);
    let before = h.state(1);
    h.saves(false);
    h.change(1, |c| c.traffic.rx = Some(2_001));
    for pass in 1..=3 {
        h.b.tick_once().await;
        assert!(!h.runs(1) && !h.runs(2) && h.runs(3));
        // The listing of the first pass still has them running.
        let want = if pass == 1 { "" } else { UNSAVED };
        assert_eq!([1, 2, 3].map(|id| h.reason(id)), [want, want, ""]);
    }
    assert_eq!((h.said("stop"), h.said("auto")), (2, 0));
    assert!(!h.capped() && h.b.proxy_notifications().is_empty());
    assert_eq!((h.cap_notices(), h.state(1)), (0, before));
    h.saves(true);
    h.b.tick_once().await;
    assert!(h.runs(1) && h.runs(2) && h.runs(3));
    assert_eq!([1, 2, 3].map(|id| h.reason(id)), [""; 3]);
    assert_eq!(h.used(1), 2_001);
    assert!(h.b.cut.lock().unwrap().is_empty());
}

/// One short failure stops nothing and is not told of. A busy store has had its tries.
#[tokio::test(start_paused = true)]
async fn s43_one_failure_to_save_the_use_stops_nothing() {
    for fails in [1, 2] {
        let h = limited_and_not().await;
        h.saves(false);
        let works: Box<dyn FnOnce(&ProxyBindings) + Send> = Box::new(|b| {
            let sql = "DROP TRIGGER stuck";
            let done = b.app.with_store(|s| s.connection().execute_batch(sql));
            done.unwrap().unwrap();
        });
        h.b.seams
            .lock()
            .unwrap()
            .insert("write", (fails + 1, works));
        h.change(1, |c| c.traffic.rx = Some(2_001));
        h.b.tick_once().await;
        assert_eq!(h.runs(1), fails == 1);
        assert_eq!(h.count_errors().len(), fails - 1);
        assert_eq!(h.used(1), if fails == 1 { 2_001 } else { 1 });
    }
    let code = |code| {
        let e = rusqlite::ffi::Error::new(code);
        cashpilot_store_desktop::Error::Sqlite(rusqlite::Error::SqliteFailure(e, None))
    };
    assert!(crate::db::was_busy(&code(rusqlite::ffi::SQLITE_BUSY)));
    assert!(!crate::db::was_busy(&code(rusqlite::ffi::SQLITE_FULL)));
}

/// All proxies are counted in one write, so a store that is busy is waited for once.
#[tokio::test(start_paused = true)]
async fn s43_all_proxies_are_counted_in_one_write() {
    let h = limited_and_not().await;
    (1..=3).for_each(|id| h.change(id, |c| c.traffic.rx = Some(2_001)));
    h.sql("CREATE TRIGGER stuck BEFORE UPDATE ON proxies WHEN OLD.id=3 BEGIN SELECT RAISE(ABORT,'blocked'); END");
    h.b.tick_once().await;
    assert_eq!([1, 2, 3].map(|id| h.used(id)), [1; 3]);
}

/// What cannot be read can have a limit, so it is stopped as often as it runs. It keeps no
/// other proxy from being counted.
#[tokio::test(start_paused = true)]
async fn s43_a_proxy_that_cannot_be_read_is_stopped_alone() {
    for broken in ["state='{'", "value='x'"] {
        let h = limited_and_not().await;
        (1..=3).for_each(|id| h.change(id, |c| c.traffic.rx = Some(2_001)));
        h.sql(&format!("UPDATE proxies SET {broken} WHERE id=1"));
        for _ in 0..2 {
            h.b.tick_once().await;
            assert!(!h.runs(1) && h.runs(2) && h.runs(3), "{broken}");
            h.change(1, |c| c.status = "running".into());
        }
        assert_eq!([2, 3].map(|id| h.used(id)), [2_001; 2]);
        assert_eq!(h.count_errors().len(), 1);
    }

    // Nothing at all can be read.
    let h = limited_and_not().await;
    h.sql("ALTER TABLE proxies RENAME TO away");
    h.b.tick_once().await;
    assert!(!h.runs(1) && !h.runs(2) && !h.runs(3));
    h.sql("ALTER TABLE away RENAME TO proxies");
    h.b.tick_once().await;
    assert!(h.runs(1) && h.runs(2) && h.runs(3));
}

/// A start, a deploy and one by the app write the state first, also when nothing in it
/// changes. A store that takes no writes refuses them before Docker is asked.
#[tokio::test(start_paused = true)]
async fn s43_nothing_starts_that_cannot_be_saved() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    // A start that failed leaves nothing to change for the next one.
    h.p.fail.store(true, SeqCst);
    h.b.start_proxied_copy("sample", 1).await.unwrap_err();
    h.p.fail.store(false, SeqCst);
    let before = h.b.read(|db| db.records(1)).unwrap().remove(0);
    h.saves(false);
    h.p.calls.lock().unwrap().clear();
    let ack = ["account_risk".into()];
    h.b.start_proxied_copy("sample", 1).await.unwrap_err();
    h.b.deploy_proxied_copy("sample", 1, &ack)
        .await
        .unwrap_err();
    let held = h.b.try_hold("sample", TURN).unwrap();
    h.set_down(1);
    let own = Some("203.0.113.9");
    let start = h.b.recover(&*h.p, &before, own, false, held).await;
    start.unwrap_err();
    assert_eq!(h.p.calls(), ["reread"]);
    let after = h.b.read(|db| db.records(1)).unwrap().remove(0);
    assert_eq!(after.acknowledged, before.acknowledged);
    assert!(!after.owner && !after.capped && !after.tripped);
}

/// A total, the readings that it is made of and its period are saved together or not at
/// all, so the same reading is never counted twice and no cap is lost in between.
#[tokio::test(start_paused = true)]
async fn s43_a_use_that_was_not_saved_is_counted_once() {
    for new_period in [false, true] {
        let h = deployed_copies(1).await;
        h.b.tick_once().await;
        h.saves(false);
        if new_period {
            NOW.set(NOW.get() + 7 * 86_400);
        }
        let read = h.p.live.lock().unwrap()[0].traffic.clone();
        h.change(1, |c| c.traffic.rx = Some(900_000_001));
        h.b.tick_once().await;
        assert!(!h.runs(1));
        // A tunnel that is stopped has no counters.
        h.change(1, |c| (c.traffic.rx, c.traffic.tx) = (None, None));
        h.saves(true);
        h.b.tick_once().await;
        assert_eq!(h.used(1), u64::from(!new_period));
        for _ in 0..2 {
            h.change(1, |c| {
                c.traffic = read.clone();
                c.traffic.rx = Some(900_000_001)
            });
            h.b.tick_once().await;
            let used = 900_000_001 - u64::from(new_period);
            assert_eq!((h.used(1), h.cap_notices()), (used, 1), "{new_period}");
            assert!(!h.runs(1));
        }
    }
}

/// An edit of the limit finds only what is stored: a limit that is raised, taken away and
/// set again brings back no cap that was never saved.
#[tokio::test(start_paused = true)]
async fn s43_an_edit_after_a_failed_save_brings_back_no_cap() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.saves(false);
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.b.tick_once().await;
    assert!(!h.runs(1));
    let more: Values = [("cap_gb".into(), "50".into())].into();
    h.b.save_proxy(1, &more).await.unwrap_err();
    h.saves(true);
    h.b.save_proxy(1, &more).await.unwrap();
    h.change(1, |c| c.traffic.rx = Some(1));
    h.edit(1, "cap_gb", "");
    h.edit(1, "cap_gb", "1");
    assert!(h.b.proxy_notifications().is_empty());
    h.b.tick_once().await;
    assert!(h.runs(1) && h.state(1).capped_at.is_empty());
}

/// Without its limit a proxy goes on at once, also while its stops are under way.
#[tokio::test(start_paused = true)]
async fn s43_a_limit_that_is_taken_away_ends_the_stops() {
    let h = deployed_copies(2).await;
    h.b.tick_once().await;
    h.saves(false);
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(5);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.saves(true);
        h.edit(2, "cap_gb", "");
        h.saves(false);
    });
    assert!(!h.runs(1) && h.runs(2));
    h.b.tick_once().await;
    assert!(h.runs(2) && h.said("stop") == 1);
}

/// What the owner stopped stays down, and so does what was down before. A copy that cannot
/// be started again keeps the reason in view.
#[tokio::test(start_paused = true)]
async fn s43_only_what_was_stopped_for_its_use_comes_back() {
    for who in ["owner", "down before", "down since", "fails"] {
        let h = deployed_copies(1).await;
        h.b.tick_once().await;
        if who == "down before" {
            h.change(1, |c| c.app_starts = false);
            h.set_down(1);
        }
        h.saves(false);
        if who == "down since" {
            // By hand, while the listing that has it running is on its way.
            h.change(1, |c| c.app_starts = false);
            *h.p.status_takes.lock().unwrap() = Duration::from_secs(5);
            tokio::join!(h.b.tick_once(), async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                h.set_down(1);
            });
            assert_eq!(h.said("stop"), 1);
        } else {
            h.b.tick_once().await;
        }
        assert!(!h.runs(1));
        if who == "owner" {
            h.b.stop_proxied_copy("sample", 1).await.unwrap();
        }
        h.p.start_hangs.store(who == "fails", SeqCst);
        h.saves(true);
        for _ in 0..2 {
            h.b.tick_once().await;
            assert!(!h.runs(1), "{who}");
            let want = if who == "fails" { UNSAVED } else { "" };
            assert_eq!(h.reason(1), want, "{who}");
        }
        h.p.start_hangs.store(false, SeqCst);
        h.b.tick_once().await;
        assert_eq!(h.runs(1), who == "fails", "{who}");
    }
}

/// A start by the owner that worked, but could not be saved, leaves the mark of the stop
/// before it. The app cannot tell that from a stop, so the copy stays down as stopped by
/// its owner, and only its owner brings it back. That is why the answer is an error.
#[tokio::test(start_paused = true)]
async fn s43_a_start_that_was_not_saved_stays_the_stop_before_it() {
    let h = deployed_copies(1).await;
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    *h.p.start_takes.lock().unwrap() = Duration::from_secs(5);
    let (started, ()) = tokio::join!(h.b.start_proxied_copy("sample", 1), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.saves(false);
    });
    let said = started.unwrap_err();
    assert!(said.starts_with("The copy was started, but this could not be saved: "));
    assert!(!h.runs(1));
    h.saves(true);
    h.b.tick_once().await;
    assert!(!h.runs(1));
    assert_eq!(h.reason(1), "");
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert!(h.runs(1));
}

/// Copy 1, which the app does not start, in a pass that cannot save its use and that gets
/// no answer to the stop. The use can be saved again after it.
async fn unanswered_for_its_use() -> Harness {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.change(1, |c| c.app_starts = false);
    h.saves(false);
    h.p.stop_hangs.store(true, SeqCst);
    h.b.tick_once().await;
    h.p.stop_hangs.store(false, SeqCst);
    assert!(h.runs(1) && h.said("stop") == 1);
    h.saves(true);
    h
}
impl Harness {
    /// The copy went down by itself, and two passes leave it so and say nothing of its use.
    async fn stays_down(&self, case: &str) {
        self.set_down(1);
        for _ in 0..2 {
            self.b.tick_once().await;
            assert!(!self.runs(1), "{case}");
            assert_eq!(self.reason(1), "", "{case}");
        }
    }
}

/// Whatever runs since such a stop is another run: that it ends later is not that stop.
#[tokio::test(start_paused = true)]
async fn s43_what_was_started_since_is_not_stopped_for_its_use() {
    for by in ["deploy", "owner", "app", "outside"] {
        let h = unanswered_for_its_use().await;
        match by {
            "deploy" => {
                let ack = ["account_risk".into()];
                h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
            }
            "owner" => h.b.start_proxied_copy("sample", 1).await.unwrap(),
            "app" => {
                h.set_down(1);
                NOW.set(NOW.get() + 500);
                h.b.tick_once().await;
                assert!(h.runs(1));
                assert_eq!(h.reason(1), "");
            }
            // It ran on. The second listing is from after the use was saved.
            _ => {
                h.b.tick_once().await;
                h.b.tick_once().await;
            }
        }
        h.stays_down(by).await;
    }
}

/// A stop without an answer that ends the copy after the use could be saved is still one of
/// the app, also when the listing of that pass had the copy running.
#[tokio::test(start_paused = true)]
async fn s43_a_late_stop_for_the_use_is_made_good() {
    let h = unanswered_for_its_use().await;
    h.b.tick_once().await;
    h.set_down(1);
    h.b.tick_once().await;
    assert!(h.runs(1));

    // It ends the copy while the next pass lists it, so the second stop finds it down.
    let h = unanswered_for_its_use().await;
    h.saves(false);
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(5);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.set_down(1);
    });
    assert_eq!(h.said("stop"), 2);
    h.saves(true);
    h.b.tick_once().await;
    assert!(h.runs(1));
}

/// The use that is saved at last can be over the limit. Then the cap is what holds the
/// copy, and it comes back when that is lifted.
#[tokio::test(start_paused = true)]
async fn s43_a_cap_takes_over_from_a_stop_for_the_use() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.change(1, |c| c.app_starts = false);
    h.saves(false);
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.b.tick_once().await;
    h.b.tick_once().await;
    assert_eq!(h.reason(1), UNSAVED);
    h.saves(true);
    for _ in 0..2 {
        h.b.tick_once().await;
        assert!(!h.runs(1) && cap_notice(&h).starts_with("Stopped"));
        assert_eq!(h.reason(1), "");
    }
    h.b.reset_proxy_usage(1).await.unwrap();
    assert!(h.runs(1));
}

/// A stop without an answer can end the copy after it was started again. Nothing tells
/// that from any other end: the copy is shown as down, without a reason, until its owner
/// starts it.
#[tokio::test(start_paused = true)]
async fn s43_a_late_stop_after_a_start_leaves_the_copy_to_its_owner() {
    let h = unanswered_for_its_use().await;
    h.sql("CREATE TRIGGER stuck BEFORE UPDATE ON proxies BEGIN SELECT RAISE(ABORT,'blocked'); END");
    NOW.set(NOW.get() + 60);
    h.b.tick_once().await;
    assert!(!h.runs(1) && h.said("stop") == 2);
    h.saves(true);
    h.b.tick_once().await;
    assert!(h.runs(1));
    h.stays_down("late").await;
    let v = h.b.get_proxies_state().unwrap().proxies.remove(0);
    let c = &v.copies[0];
    assert_eq!((&*c.status, c.stopped_by_cap), ("exited", false));
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert!(h.runs(1));
}

/// The owner's stop counts from when it is recorded, also when Docker then fails.
#[tokio::test(start_paused = true)]
async fn s43_a_failed_stop_by_the_owner_ends_the_one_for_the_use() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.saves(false);
    h.b.tick_once().await;
    h.b.tick_once().await;
    assert_eq!(h.reason(1), UNSAVED);
    h.p.fail.store(true, SeqCst);
    h.b.stop_proxied_copy("sample", 1).await.unwrap_err();
    assert_eq!(h.reason(1), "");
    assert!(h.b.cut.lock().unwrap().is_empty());
    h.p.fail.store(false, SeqCst);
    h.saves(true);
    h.stays_down("owner").await;
}

/// The reason is for a copy that is down, and only by the newest listing.
#[tokio::test(start_paused = true)]
async fn s43_only_a_copy_that_is_down_shows_the_reason() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.saves(false);
    h.b.tick_once().await;
    h.b.tick_once().await;
    assert_eq!(h.reason(1), UNSAVED);
    h.saves(true);
    h.p.start_hangs.store(true, SeqCst);
    for (earner, tunnel, want) in [
        ("paused", "paused", ""),
        ("running", "exited", ""),
        ("exited", "running", ""),
        ("exited", "exited", UNSAVED),
    ] {
        h.change(1, |c| {
            (c.status, c.tunnel_status) = (earner.into(), tunnel.into())
        });
        h.b.tick_once().await;
        assert_eq!(h.reason(1), want, "{earner} {tunnel}");
    }
    h.p.status_fails.store(true, SeqCst);
    h.b.tick_once().await;
    assert_eq!(h.reason(1), "");
}

/// Nothing of a copy that is removed, or of a proxy that is deleted, is left for the next
/// one. A deploy that replaced the copy and then failed is told of as that.
#[tokio::test(start_paused = true)]
async fn s43_a_removed_copy_leaves_no_reason_behind() {
    for then in ["deploy", "delete", "redeploy", "refused"] {
        let h = deployed_copies(1).await;
        h.b.tick_once().await;
        h.change(1, |c| c.app_starts = false);
        h.saves(false);
        h.b.tick_once().await;
        h.b.tick_once().await;
        assert_eq!(h.reason(1), UNSAVED);
        h.saves(true);
        h.p.status_fails.store(true, SeqCst);
        let gone = h.p.live.lock().unwrap().clone();
        if then == "deploy" || then == "delete" {
            h.b.remove_proxied_copy("sample", 1).await.unwrap();
            assert!(h.b.cut.lock().unwrap().is_empty());
        }
        if then == "delete" {
            h.b.delete_proxy(1).unwrap();
            assert!(h.b.uncounted.lock().unwrap().is_empty());
        } else {
            h.p.fail.store(true, SeqCst);
            h.p.not_created.store(then == "refused", SeqCst);
            let ack = ["account_risk".into()];
            let failed = h.b.deploy_proxied_copy("sample", 1, &ack).await;
            failed.unwrap_err();
            h.p.fail.store(false, SeqCst);
        }
        assert_eq!(h.b.cut.lock().unwrap().is_empty(), then != "refused");
        h.p.status_fails.store(false, SeqCst);
        *h.p.live.lock().unwrap() = gone;
        if then == "refused" {
            // Nothing was replaced, so it is still the copy that was stopped.
            h.b.tick_once().await;
            assert!(h.runs(1));
        } else if then != "delete" {
            h.stays_down(then).await;
        }
    }
}

/// A copy can be in the listing without a record. Its stop is forgotten with its proxy.
#[tokio::test(start_paused = true)]
async fn s43_a_deleted_proxy_leaves_no_stop_behind() {
    let h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.sql("DELETE FROM proxied_copies");
    h.saves(false);
    h.b.tick_once().await;
    assert_eq!(h.b.cut.lock().unwrap().len(), 1);
    h.b.delete_proxy(1).unwrap();
    assert!(h.b.cut.lock().unwrap().is_empty() && h.b.uncounted.lock().unwrap().is_empty());
}

/// An app that starts anew knows nothing of what could not be saved, and needs nothing of
/// it: what runs is stopped while that lasts, and comes back after it.
#[tokio::test(start_paused = true)]
async fn s43_a_new_app_holds_what_cannot_be_saved() {
    let mut h = deployed_copies(1).await;
    h.b.tick_once().await;
    h.saves(false);
    h.change(1, |c| c.traffic.rx = Some(900_000_001));
    h.b.tick_once().await;
    assert!(!h.runs(1));
    let catalog = Arc::new(Catalog::load_entries([], None).unwrap());
    let services = ServiceManager::new(h.b.app.clone(), catalog);
    services.catalog_provider().set_custom(vec![service()]);
    h.b = ProxyBindings::new(h.b.app.clone(), &services, Some(h.p.clone()));
    h.b.now = || NOW.get();
    // Its tunnel was started from outside, and counts from the beginning.
    h.change(1, |c| {
        (c.status, c.tunnel_status) = ("running".into(), "running".into());
        c.traffic.rx = Some(1);
    });
    h.b.tick_once().await;
    assert!(!h.runs(1));
    h.saves(true);
    h.b.tick_once().await;
    assert!(h.runs(1) && h.used(1) == 1);
}

/// A stored cap stays one while nothing can be saved, also in a new period: its open stop
/// goes on, it is told once, and its copies wait for the period and not for the store.
#[tokio::test(start_paused = true)]
async fn s43_a_stored_cap_holds_while_nothing_can_be_saved() {
    for (new_period, marked) in [(false, true), (true, true), (false, false)] {
        let h = deployed_copies(1).await;
        h.change(1, |c| c.traffic.rx = Some(900_000_001));
        h.p.fail.store(true, SeqCst);
        h.b.tick_once().await;
        h.p.fail.store(false, SeqCst);
        assert!(h.runs(1));
        if !marked {
            h.sql("UPDATE proxied_copies SET stopped_by_cap=0");
        }
        h.saves(false);
        if new_period {
            NOW.set(NOW.get() + 7 * 86_400);
        }
        for _ in 0..2 {
            h.b.tick_once().await;
            assert!(!h.runs(1) && cap_notice(&h).starts_with("Stopped"));
            assert_eq!(h.reason(1), "");
            assert!(h.b.cut.lock().unwrap().is_empty());
        }
        h.saves(true);
        h.b.tick_once().await;
        assert_eq!((h.runs(1), h.cap_notices()), (new_period, 1));
        assert_eq!(h.capped(), !new_period);
    }
}

/// That the use cannot be saved is said once, and again after it worked in between.
#[tokio::test(start_paused = true)]
async fn s43_a_use_that_cannot_be_saved_is_said_once() {
    let h = limited_and_not().await;
    for times in 1..=2 {
        h.saves(false);
        for _ in 0..3 {
            h.b.tick_once().await;
        }
        let said = h.count_errors();
        assert_eq!(said.len(), times);
        assert!(said[0].starts_with("The use of proxy 1, 2, 3 cannot be saved: "));
        h.saves(true);
        h.b.tick_once().await;
    }
}

/// An answer can be late and name a login that was changed since. It is hidden also when
/// the copy that had that login was started again meanwhile.
#[tokio::test(start_paused = true)]
async fn a_late_error_never_shows_a_login_that_was_replaced_meanwhile() {
    for stale in [false, true] {
        let h = one_fails_with_the_login_of_two().await;
        let mut v = values();
        v.insert("host".into(), "other-2.net".into());
        if stale {
            h.b.save_proxy(2, &v).await.unwrap();
        }
        h.p.fail.store(true, SeqCst);
        *h.p.test_takes.lock().unwrap() = Duration::from_secs(5);
        let (tested, ()) = tokio::join!(h.b.test_proxy(1), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            h.p.fail.store(false, SeqCst);
            if !stale {
                h.b.save_proxy(2, &v).await.unwrap();
            }
            h.b.start_proxied_copy("sample", 2).await.unwrap();
        });
        let kept = h.state(1).last_test.unwrap().error;
        for said in [tested.unwrap_err(), kept] {
            assert!(said.starts_with("Message hidden, "), "{stale} {said}");
        }
    }
}

/// After a reset the mark of the cap is still there until the copy runs, which does not say
/// that it is down.
#[tokio::test(start_paused = true)]
async fn s43_after_a_reset_only_a_listing_shows_a_copy_as_stopped() {
    let h = deployed().await;
    h.p.live.lock().unwrap()[0].traffic.rx = Some(900_000);
    h.b.tick_once().await;
    h.uncap();
    let shown = |status: Option<&str>| {
        let mut last = h.b.last.lock().unwrap();
        last.truncate(usize::from(status.is_some()));
        for (c, _) in last.iter_mut() {
            c.status = status.unwrap().into();
            c.tunnel_status = c.status.clone();
        }
        drop(last);
        h.b.get_proxies_state().unwrap().proxies[0].copies[0].stopped_by_cap
    };
    assert!(shown(Some("exited")));
    assert!(!shown(Some("paused")) && !shown(Some("running")));
    assert!(!shown(None));
}

/// The exit of a deploy belongs to the connection that the copy was given.
#[tokio::test(start_paused = true)]
async fn s38_a_deploy_during_an_edit_answers_without_an_exit() {
    for edited in [false, true] {
        let h = fixture();
        h.b.save_proxy(0, &values()).await.unwrap();
        *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(5);
        let ack = ["account_risk".into()];
        let (result, ()) = tokio::join!(h.b.deploy_proxied_copy("sample", 1, &ack), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut v = values();
            if edited {
                v.insert("host".into(), "other.net".into());
            }
            h.b.save_proxy(1, &v).await.unwrap();
        });
        let r = result.unwrap();
        assert_eq!(r.exit_ip.is_empty(), edited);
        assert_eq!(r.country.is_empty(), edited);
        assert_eq!(r.warning.is_empty(), edited);
    }
}

/// A deploy that worked, but could not be saved, answers with that. The copy runs on.
#[tokio::test(start_paused = true)]
async fn s38_a_deploy_that_was_not_saved_is_no_success() {
    let h = deployed_copies(1).await;
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(5);
    let ack = ["account_risk".into()];
    let (result, ()) = tokio::join!(h.b.deploy_proxied_copy("sample", 1, &ack), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.records_change(false);
    });
    let said = result.unwrap_err();
    assert!(said.starts_with("The copy was started, but this could not be saved: "));
    assert!(h.runs(1));
    h.records_change(true);
    h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
}

/// A second deploy can replace the tunnel of the first one before that has its answer, also
/// with the same connection. The exit of a tunnel that is gone is not told.
#[tokio::test(start_paused = true)]
async fn s38_a_deploy_that_was_replaced_answers_without_an_exit() {
    let h = deployed_copies(1).await;
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(5);
    let ack = ["account_risk".into()];
    let (first, second) = tokio::join!(h.b.deploy_proxied_copy("sample", 1, &ack), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.change(1, |c| c.traffic.tunnel_id = "t2".into());
        h.b.deploy_proxied_copy("sample", 1, &ack).await
    });
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.exit_ip.is_empty() && first.country.is_empty() && first.warning.is_empty());
    assert_eq!((&*second.exit_ip, &*second.country), ("203.0.113.9", "DE"));
}

/// Copies that are down are looked at again for each service at once, and one after the
/// other within a service.
#[tokio::test(start_paused = true)]
async fn s43_no_service_waits_for_a_look_at_another_one() {
    let h = deployed_copies(2).await;
    h.b.tick_once().await;
    for id in [1, 2] {
        h.add(id, "zeta");
        h.set_down(id);
        h.change(id, |c| c.traffic.rx = Some(900_000_001));
    }
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(10);
    h.p.calls.lock().unwrap().clear();
    let began = tokio::time::Instant::now();
    h.b.tick_once().await;
    assert_eq!(
        (h.said("tick"), h.said("reread"), h.cap_notices()),
        (1, 4, 2)
    );
    assert_eq!(began.elapsed().as_secs(), 30);
}

/// The write that begins a start refuses it when the cap was reached since the last look.
#[tokio::test]
async fn s43_no_start_begins_for_a_capped_proxy() {
    let h = deployed().await;
    let (held, _guard) = h.b.try_hold("sample", TURN).unwrap();
    let before = h.b.read(|db| db.load(1)).unwrap().1;
    let mut capped = before.clone();
    capped.capped_at = "2024-01-01T00:00:00Z".into();
    capped.cap_reason = "Work reached its cap".into();
    h.b.write(|db| db.save_state(1, &capped)).unwrap();
    let said = h.b.write(|db| db.starting(&held, 1, false).map(|_| ()));
    assert!(said.unwrap_err().contains("reached"));
    assert_eq!(h.b.read(|db| db.load(1)).unwrap().1, capped);
    h.b.write(|db| db.save_state(1, &before)).unwrap();
    h.b.write(|db| db.starting(&held, 1, false).map(|_| ()))
        .unwrap();
}

/// Without its own public address this computer cannot tell whether a proxy hides it. Nothing
/// starts then, and what runs goes on.
#[tokio::test(start_paused = true)]
async fn s44_nothing_starts_while_the_own_address_is_unknown() {
    let h = deployed().await;
    h.p.no_own.store(true, SeqCst);
    let told = || {
        let own =
            |e: &&AppEvent| matches!(e, AppEvent::Error { scope, .. } if scope == "proxy-own-ip");
        h.sink.events().iter().filter(own).count()
    };
    let before = h.b.read(|db| db.load(1)).unwrap().1;
    for e in [
        h.b.test_proxy(1).await.unwrap_err(),
        h.b.start_proxied_copy("sample", 1).await.unwrap_err(),
        h.b.deploy_proxied_copy("sample", 1, &["account_risk".into()])
            .await
            .unwrap_err(),
    ] {
        assert!(
            e.contains("public address of this computer is not known"),
            "{e}"
        );
    }
    assert_eq!((h.p.calls(), told()), (vec![], 0));
    let after = h.b.read(|db| db.load(1)).unwrap().1;
    assert_eq!(json!(before), json!(after));
    h.b.tick_once().await;
    assert!(h.up() && told() == 0);
    // Down, and to be started by the pass.
    h.is("exited");
    for _ in 0..3 {
        h.b.tick_once().await;
    }
    assert_eq!(told(), 1);
    // The same for one that waited for a new period: it keeps its mark.
    h.sql("UPDATE proxied_copies SET stopped_by_cap=1");
    assert_eq!(h.b.reset_proxy_usage(1).await.unwrap(), [""; 0]);
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].capped);
    assert!(!h.p.calls().iter().any(|c| c == "auto" || c == "stop"));
    assert_eq!(told(), 1);
    h.p.no_own.store(false, SeqCst);
    h.b.tick_once().await;
    assert!(h.up());
    h.p.no_own.store(true, SeqCst);
    h.is("exited");
    h.b.tick_once().await;
    assert_eq!(told(), 2);
}

/// What a copy needs is done after the limits are held, and never against a mark.
#[tokio::test(start_paused = true)]
async fn s44_a_pass_repairs_what_a_copy_needs() {
    let h = deployed().await;
    let pass = async || {
        h.p.calls.lock().unwrap().clear();
        h.b.tick_once().await;
        h.p.calls()
    };
    h.copy("sample", |c| c.needs = true);
    assert_eq!(pass().await, ["tick", "repair 1 sample"]);
    // One that is down and that the pass starts needs nothing else.
    h.copy("sample", |c| c.tunnel_status = "exited".into());
    assert_eq!(pass().await, ["tick", "reread", "auto"]);
    h.is("running");
    for mark in ["stopped_by_owner", "tripped"] {
        h.sql(&format!("UPDATE proxied_copies SET {mark}=1"));
        assert_eq!(pass().await, ["tick", "down 1 sample"], "{mark}");
        h.sql(&format!("UPDATE proxied_copies SET {mark}=0"));
    }
    // Something that it must agree to first.
    h.sql("UPDATE proxied_copies SET acknowledged=''");
    assert_eq!(pass().await, ["tick", "down 1 sample"]);
    h.sql("UPDATE proxied_copies SET acknowledged='account_risk'");
    // The trip is written before both parts are stopped.
    h.copy("sample", |c| c.tripped = true);
    assert_eq!(pass().await, ["tick", "reread", "down 1 sample"]);
    assert!(h.b.read(|db| db.records(1)).unwrap()[0].tripped);
    h.copy("sample", |c| c.tripped = false);
    h.sql("UPDATE proxied_copies SET tripped=0");
    // At the limit the stop is first.
    h.copy("sample", |c| c.traffic.rx = Some(900_000));
    assert_eq!(pass().await, ["tick", "stop", "down 1 sample"]);
    // Without a record nothing says that it may run.
    h.b.reset_proxy_usage(1).await.unwrap();
    h.copy("sample", |c| c.traffic.rx = Some(0));
    h.is("running");
    h.sql("DELETE FROM proxied_copies");
    assert_eq!(pass().await, ["tick", "down 1 sample"]);
}

#[tokio::test(start_paused = true)]
async fn s44_a_repair_that_fails_is_said_once() {
    let h = deployed().await;
    let said = || {
        let sql = "SELECT count(*) FROM runtime_events WHERE event='proxied_repair_error'";
        h.b.app
            .with_store_mut(|s| s.write(|tx| Ok(tx.query_row(sql, [], |r| r.get::<_, i64>(0))?)))
            .unwrap()
            .unwrap()
    };
    let fails = |e: Option<&str>| *h.p.repair_fails.lock().unwrap() = e.map(str::to_owned);
    h.copy("sample", |c| c.needs = true);
    fails(Some("first"));
    for _ in 0..3 {
        h.b.tick_once().await;
    }
    assert_eq!(said(), 1);
    fails(Some("second"));
    h.b.tick_once().await;
    assert_eq!(said(), 2);
    // Again only after it needed nothing.
    h.copy("sample", |c| c.needs = false);
    h.b.tick_once().await;
    h.copy("sample", |c| c.needs = true);
    h.b.tick_once().await;
    assert_eq!(said(), 3);
}

/// The app closes while a copy is stopped at its limit: the stop ends and is written, and
/// nothing new begins.
#[tokio::test(start_paused = true)]
async fn s44_a_pass_ends_what_it_began_when_the_app_closes() {
    let h = capped_copies(3).await;
    h.add(1, "zeta");
    *h.p.stop_takes.lock().unwrap() = Duration::from_secs(5);
    let cancel = CancellationToken::new();
    let began = tokio::time::Instant::now();
    tokio::join!(h.b.run_ticker(cancel.clone()), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
    });
    assert_eq!(began.elapsed(), Duration::from_secs(5));
    // One of each service had begun. The other two of the first wait for the next start.
    assert_eq!(since(&h, began), ["stop 1 sample 0", "stop 1 zeta 0"]);
    let records = h.b.read(|db| db.records(1)).unwrap();
    assert!(records.len() == 2 && records.iter().all(|r| r.capped));
    assert_eq!(h.p.sweeps.load(SeqCst), 0);
    // A listing that hangs does not keep the app.
    h.p.status_hangs.store(true, SeqCst);
    let cancel = CancellationToken::new();
    let began = tokio::time::Instant::now();
    tokio::join!(h.b.run_ticker(cancel.clone()), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
    });
    assert_eq!(began.elapsed(), Duration::from_secs(1));
}

/// Neither a start nor a repair begins after that.
#[tokio::test(start_paused = true)]
async fn s44_nothing_starts_once_the_app_closes() {
    for needs in [false, true] {
        let h = deployed().await;
        if needs {
            h.copy("sample", |c| c.needs = true);
        } else {
            h.is("exited");
        }
        *h.p.status_takes.lock().unwrap() = Duration::from_secs(5);
        let cancel = CancellationToken::new();
        // The listing is over, and what follows waits for the service.
        let (held, guard) = h.b.slugs.try_lock("sample").unwrap();
        *h.p.own_takes.lock().unwrap() = Duration::from_secs(3);
        tokio::join!(h.b.run_ticker(cancel.clone()), async {
            tokio::time::sleep(Duration::from_secs(6)).await;
            cancel.cancel();
            drop((held, guard));
        });
        assert_eq!(h.p.calls(), ["tick"], "{needs}");
    }
}

#[tokio::test(start_paused = true)]
async fn s44_a_change_that_waits_for_a_service_ends_when_the_app_closes() {
    let h = deployed().await;
    let _held = h.b.slugs.try_lock("sample").unwrap();
    let began = tokio::time::Instant::now();
    let (said, ()) = tokio::join!(h.b.stop_proxied_copy("sample", 1), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.b.app.cancel();
    });
    assert!(said.unwrap_err().contains("closing"));
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(!h.b.read(|db| db.records(1)).unwrap()[0].owner);
}

/// The tunnel that a deploy left behind goes under the lock of its service.
#[tokio::test(start_paused = true)]
async fn s44_leftovers_of_a_deploy_go_unless_the_service_is_busy() {
    for busy in [false, true] {
        let h = deployed().await;
        *h.p.sweep.lock().unwrap() = Sweep::Clean;
        *h.p.left.lock().unwrap() = vec![("sample".into(), 1), ("zeta".into(), 1)];
        let _held = busy.then(|| h.b.slugs.try_lock("sample").unwrap());
        let cancel = CancellationToken::new();
        tokio::join!(h.b.run_ticker(cancel.clone()), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancel.cancel();
        });
        let cleared = h.p.calls().into_iter().filter(|c| c.starts_with("clear"));
        let want = ["clear sample", "clear zeta"];
        assert_eq!(cleared.collect::<Vec<_>>(), want[usize::from(busy)..]);
    }
}

#[tokio::test(start_paused = true)]
async fn s44_only_a_copy_that_works_may_be_started_again() {
    let h = deployed().await;
    let may = || h.b.restart_allowed("sample", 1).is_ok();
    assert!(!may(), "nothing is known yet");
    h.b.tick_once().await;
    assert!(may() && h.b.restart_allowed("other", 1).is_err());
    for mark in ["stopped_by_owner", "stopped_by_cap", "tripped"] {
        h.sql(&format!("UPDATE proxied_copies SET {mark}=1"));
        assert!(!may(), "{mark}");
        h.sql(&format!("UPDATE proxied_copies SET {mark}=0"));
    }
    let with = async |f: fn(&mut LiveCopy)| {
        let good = h.p.live.lock().unwrap().clone();
        h.copy("sample", f);
        h.b.tick_once().await;
        let is = may();
        *h.p.live.lock().unwrap() = good;
        is
    };
    assert!(with(|_| ()).await);
    assert!(!with(|c| c.traffic.exit_ip.clear()).await);
    assert!(!with(|c| c.needs = true).await);
    assert!(!with(|c| c.traffic.rx = Some(900_000)).await);
}

/// Why a copy cannot run is shown with it, but not over a reason that explains more.
#[tokio::test(start_paused = true)]
async fn s44_the_problem_of_a_copy_that_is_down_is_shown() {
    let h = deployed().await;
    h.is("exited");
    h.copy("sample", |c| {
        c.app_starts = false;
        c.problem = "deploy it again".into()
    });
    h.b.tick_once().await;
    let shown = || {
        h.b.get_proxies_state().unwrap().proxies[0].copies[0]
            .stopped_reason
            .clone()
    };
    assert_eq!(shown(), "deploy it again");
    h.is("running");
    h.b.tick_once().await;
    assert_eq!(shown(), "");
}

/// One that can leave through this computer's own address is stopped in each pass. That waits
/// neither for a start, which may never come, nor for the own address.
#[tokio::test(start_paused = true)]
async fn s44_a_copy_outside_its_tunnel_does_not_wait_for_a_start() {
    for (known, by_app) in [(false, true), (true, true), (false, false)] {
        let h = deployed().await;
        h.p.no_own.store(!known, SeqCst);
        h.copy("sample", |c| {
            c.needs = true;
            c.outside = true;
            c.app_starts = by_app;
            c.tunnel_status = "exited".into()
        });
        if !by_app {
            // The app stopped it because the use could not be saved.
            h.b.cut.lock().unwrap().insert((1, "sample".into()));
        }
        h.p.calls.lock().unwrap().clear();
        for _ in 0..2 {
            h.b.tick_once().await;
        }
        let repairs = |c: &&String| *c == "repair 1 sample";
        let calls = h.p.calls();
        assert_eq!(calls.iter().filter(repairs).count(), 2);
        assert_eq!(calls[1], "repair 1 sample", "before anything else");
    }
}

/// The one that can leave comes first.
#[tokio::test(start_paused = true)]
async fn s44_a_copy_outside_its_tunnel_is_seen_to_first() {
    let h = deployed().await;
    h.add(1, "zeta");
    for slug in ["sample", "zeta"] {
        h.copy(slug, |c| c.needs = true);
        h.copy(slug, |c| c.outside = slug == "zeta");
    }
    for _ in 0..2 {
        h.p.calls.lock().unwrap().clear();
        h.b.tick_once().await;
        assert_eq!(h.p.calls()[1..], ["repair 1 zeta", "repair 1 sample"]);
    }
}

/// What a copy used since the last pass is saved before each stop: Docker forgets it.
#[tokio::test(start_paused = true)]
async fn s45_the_use_until_a_stop_is_counted() {
    for what in ["owner", "removal", "start", "repair", "limit", "hangs"] {
        let h = deployed().await;
        h.b.tick_once().await;
        assert_eq!(h.used(1), 1);
        *h.p.last.lock().unwrap() = Some(160);
        let mut want = 160;
        let began = tokio::time::Instant::now();
        match what {
            "owner" => h.b.stop_proxied_copy("sample", 1).await.unwrap(),
            "removal" => h.b.remove_proxied_copy("sample", 1).await.unwrap(),
            "start" => h.b.start_proxied_copy("sample", 1).await.unwrap(),
            "repair" => {
                h.copy("sample", |c| c.needs = true);
                h.b.tick_once().await
            }
            "limit" => {
                h.copy("sample", |c| c.traffic.rx = Some(900_000));
                *h.p.last.lock().unwrap() = Some(950_000);
                h.b.tick_once().await;
                want = 950_000;
            }
            // The stop does not wait for longer.
            _ => {
                h.p.last_hangs.store(true, SeqCst);
                h.b.stop_proxied_copy("sample", 1).await.unwrap();
                assert_eq!(began.elapsed(), Duration::from_secs(5));
                assert!(!h.up());
                want = 1;
            }
        }
        assert_eq!(h.used(1), want, "{what}");
    }
}

/// The pass has its reading already when the owner stops the copy.
#[tokio::test(start_paused = true)]
async fn s45_a_reading_that_a_stop_overtook_is_not_counted_again() {
    let h = deployed().await;
    h.b.tick_once().await;
    h.copy("sample", |c| c.traffic.rx = Some(100));
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(5);
    *h.p.last.lock().unwrap() = Some(160);
    tokio::join!(h.b.tick_once(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.b.stop_proxied_copy("sample", 1).await.unwrap();
    });
    assert_eq!(h.used(1), 160);
}

/// A last count can be what reaches the limit. That is told once.
#[tokio::test(start_paused = true)]
async fn s45_a_last_count_can_reach_the_limit() {
    let h = deployed().await;
    h.b.tick_once().await;
    *h.p.last.lock().unwrap() = Some(950_000);
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    for _ in 0..2 {
        h.b.tick_once().await;
    }
    assert_eq!((h.used(1), h.cap_notices()), (950_000, 1));
    assert!(h.b.start_proxied_copy("sample", 1).await.is_err());
}

/// The first thing that comes after the reset day can be a stop. What was used until then is
/// of the new period, and the next pass does not take it away.
#[tokio::test(start_paused = true)]
async fn s45_a_last_count_after_the_reset_day_is_of_the_new_period() {
    let h = deployed().await;
    h.copy("sample", |c| c.traffic.rx = Some(40));
    h.b.tick_once().await;
    assert_eq!(h.used(1), 40);
    let old = h.state(1).period_start;
    NOW.set(NOW.get() + 7 * 86_400);
    *h.p.last.lock().unwrap() = Some(160);
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    assert_eq!(h.used(1), 120);
    assert_ne!(h.state(1).period_start, old);
    h.b.tick_once().await;
    assert_eq!(h.used(1), 120);
}

/// Docker can have counters again when such a copy is stopped.
#[tokio::test(start_paused = true)]
async fn s45_the_use_until_a_stop_without_counters_is_counted() {
    for hangs in [false, true] {
        let h = deployed().await;
        h.passes("NN").await;
        assert!(h.up() && h.used(1) == 1);
        *h.p.last.lock().unwrap() = Some(160);
        h.p.last_hangs.store(hangs, SeqCst);
        h.passes("N").await;
        assert!(!h.up());
        assert_eq!(h.used(1), if hangs { 1 } else { 160 });
    }
}

/// Slow stops make a pass longer than the gap that three passes in a row may have.
#[tokio::test(start_paused = true)]
async fn s45_long_passes_are_still_in_a_row() {
    thread_local! {
        static BEGAN: tokio::time::Instant = tokio::time::Instant::now();
    }
    let mut h = deployed_copies(5).await;
    // The clock goes with the timer here.
    h.b.now = || NOW.get() + BEGAN.with(|at| at.elapsed().as_secs() as i64);
    for id in 2..=5 {
        h.change(id, |c| c.traffic.rx = Some(1_000_000_001));
        let fails = ((id, "sample"), Duration::from_secs(100));
        h.p.stop_fails.lock().unwrap().extend([fails]);
    }
    for _ in 0..2 {
        let began = tokio::time::Instant::now();
        h.passes("N").await;
        assert!(began.elapsed() > Duration::from_secs(400));
        assert!(h.runs(1));
    }
    h.passes("N").await;
    assert!(!h.runs(1));
}

/// The timer stands still while the computer sleeps, also in the middle of a long pass.
#[tokio::test(start_paused = true)]
async fn s45_a_sleep_during_a_pass_is_a_gap() {
    let h = deployed_copies(2).await;
    h.change(2, |c| c.traffic.rx = Some(1_000_000_001));
    let fails = [((2, "sample"), Duration::from_secs(100))];
    h.p.stop_fails.lock().unwrap().extend(fails);
    h.passes("N").await;
    tokio::join!(h.passes("N"), async {
        tokio::time::sleep(Duration::from_secs(90)).await;
        NOW.set(NOW.get() + 1000);
    });
    h.passes("NN").await;
    assert!(h.runs(1));
    h.passes("N").await;
    assert!(!h.runs(1));
}

/// A copy that Docker did not answer for keeps no other one from its limit.
#[tokio::test(start_paused = true)]
async fn s45_a_slow_copy_does_not_hold_up_the_limit_of_another() {
    let h = deployed_copies(2).await;
    h.b.tick_once().await;
    h.change(1, |c| {
        (c.traffic.rx, c.traffic.tx) = (None, None);
        c.problem = "no answer".into();
    });
    h.change(2, |c| c.traffic.rx = Some(1_000_000_001));
    *h.p.status_takes.lock().unwrap() = Duration::from_secs(55);
    h.b.tick_once().await;
    assert!(h.runs(1) && !h.runs(2));
    assert_eq!((h.used(1), h.used(2)), (1, 1_000_000_001));
}

impl Harness {
    /// One pass for each letter, a minute apart: N none, R read, S silent, F no listing.
    async fn passes(&self, counters: &str) {
        for c in counters.chars() {
            let counters = match c {
                'N' => Counters::None,
                'R' => Counters::Read,
                _ => Counters::NoAnswer,
            };
            self.p.status_fails.store(c == 'F', SeqCst);
            self.copy("sample", |c| c.counters = counters);
            tokio::time::advance(Duration::from_secs(60)).await;
            self.b.tick_once().await;
        }
    }
    fn count_of(&self, call: &str) -> usize {
        self.p.calls().iter().filter(|c| *c == call).count()
    }
    fn why(&self) -> String {
        let all = self.b.get_proxies_state().unwrap().proxies;
        all[0].copies[0].stopped_reason.clone()
    }
    async fn limit(&self, gb: &str) {
        let v = [("cap_gb".to_owned(), gb.to_owned())].into();
        self.b.save_proxy(1, &v).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn s45_a_limit_that_docker_has_no_counters_for_stops_the_copy() {
    let h = deployed().await;
    h.passes("NNRNN").await;
    // Passes that follow one another at once are one.
    for _ in 0..3 {
        h.b.tick_once().await;
    }
    assert!(h.up() && h.count_of("stop") == 0);
    h.passes("N").await;
    assert!(!h.up());
    h.passes("SSS").await;
    assert_eq!((h.count_of("stop"), h.count_of("auto")), (1, 0));
    let said = |e: &AppEvent| matches!(e, AppEvent::Notice { message, .. } if message.contains("Docker or Podman"));
    assert_eq!(h.sink.events().iter().filter(|e| said(e)).count(), 1);
    assert!(h.why().contains("Docker or Podman"));
    // Without a limit there is nothing to hold.
    let h = deployed().await;
    h.limit("").await;
    h.passes("NNNNN").await;
    assert!(h.up());
}

/// Only passes that follow one another count together.
#[tokio::test(start_paused = true)]
async fn s45_a_stop_without_counters_needs_three_passes_in_a_row() {
    for apart in ["NSNSN", "NNSNN", "NNFNN"] {
        let h = deployed().await;
        h.passes(apart).await;
        assert!(h.up() && h.count_of("stop") == 0, "{apart}");
        h.passes("N").await;
        let row = apart.ends_with("NN");
        assert_eq!(h.up(), !row, "{apart}");
    }
    // The computer slept, or its clock was set. A pass that takes long is no gap.
    for (gap, stops) in [(301, false), (-301, false), (240, true)] {
        let h = deployed().await;
        h.passes("NN").await;
        NOW.set(NOW.get() + gap);
        h.passes("N").await;
        assert_eq!(h.up(), !stops, "{gap}");
        h.passes("NN").await;
        assert!(!h.up(), "{gap}");
    }
}

/// With both kinds in turn the limit is not held either, so it is said.
#[tokio::test(start_paused = true)]
async fn s45_no_reading_for_long_is_said_once_for_either_reason() {
    let h = deployed().await;
    let told = || {
        let said =
            |e: &AppEvent| matches!(e, AppEvent::Error { scope, .. } if scope == "proxy-count");
        h.sink.events().iter().filter(|e| said(e)).count()
    };
    h.passes("NSNSNSNSNS").await;
    assert_eq!(told(), 0);
    h.passes("N").await;
    assert_eq!(told(), 1);
    h.passes("SNSNSNSNSNSNSN").await;
    assert_eq!((told(), h.count_of("stop")), (1, 0));
    assert!(h.up());
    // A reading ends it, and the next time is said again.
    h.passes("RSNSNSNSNSN").await;
    assert_eq!(told(), 1);
    h.passes("S").await;
    assert_eq!(told(), 2);
}

/// Its stop is still open, so it runs.
#[tokio::test(start_paused = true)]
async fn s45_a_copy_without_counters_is_not_started_again() {
    let h = deployed().await;
    let may = || h.b.restart_allowed("sample", 1).is_ok();
    let fails = [((1, "sample"), Duration::ZERO)];
    h.p.stop_fails.lock().unwrap().extend(fails);
    h.passes("NN").await;
    assert!(may());
    h.passes("N").await;
    assert!(h.up() && !may());
}

/// A slow computer stops no copy.
#[tokio::test(start_paused = true)]
async fn s45_a_docker_that_does_not_answer_stops_nothing() {
    let h = deployed().await;
    h.passes(&"S".repeat(20)).await;
    assert!(h.up());
    let said = |e: &AppEvent| matches!(e, AppEvent::Error { scope, error } if scope == "proxy-count" && error.contains("10 minutes"));
    assert_eq!(h.sink.events().iter().filter(|e| said(e)).count(), 1);
    // The answer has all of it.
    h.copy("sample", |c| c.traffic.rx = Some(500));
    h.passes("R").await;
    assert_eq!(h.used(1), 500);
    // Without a limit nobody waits for it.
    let h = deployed().await;
    h.limit("").await;
    h.passes(&"S".repeat(20)).await;
    assert_eq!(h.sink.events().iter().filter(|e| said(e)).count(), 0);
}

/// A stop that fails is tried again, although the listing says nothing of counters any more.
#[tokio::test(start_paused = true)]
async fn s45_a_stop_without_counters_that_fails_is_tried_again() {
    let h = deployed().await;
    h.p.stop_fails
        .lock()
        .unwrap()
        .insert((1, "sample"), Duration::ZERO);
    h.passes("NNN").await;
    assert!(h.up());
    h.p.stop_fails.lock().unwrap().clear();
    h.passes("S").await;
    assert!(!h.up());
}

/// The reason outlives the app and the period. Only what the user does ends it.
#[tokio::test(start_paused = true)]
async fn s45_a_stop_without_counters_lasts_until_the_user_ends_it() {
    let stopped = async || {
        let mut h = deployed().await;
        h.passes("NNN").await;
        h.copy("sample", |c| c.app_starts = true);
        let services = ServiceManager::new(
            h.b.app.clone(),
            Arc::new(Catalog::load_entries([], None).unwrap()),
        );
        services.catalog_provider().set_custom(vec![service()]);
        h.b = ProxyBindings::new(h.b.app.clone(), &services, Some(h.p.clone()));
        h.b.now = || NOW.get();
        assert!(h.why().contains("Docker or Podman"));
        // Another copy can have reached the limit since then, which marks this one too.
        h.sql("UPDATE proxied_copies SET stopped_by_cap=1");
        h.b.reset_proxy_usage(1).await.unwrap();
        h.sql("UPDATE proxied_copies SET stopped_by_cap=0");
        assert_eq!(h.count_of("auto"), 0);
        h.p.calls.lock().unwrap().clear();
        h.b.tick_once().await;
        // Nor is it looked at each minute.
        assert!(!h.up() && h.p.calls() == ["tick"]);
        assert!(h.why().contains("Docker or Podman"));
        h
    };
    let h = stopped().await;
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert!(h.up() && h.why().is_empty());
    h.is("exited");
    h.b.tick_once().await;
    assert!(h.up(), "it comes back like any other");

    let h = stopped().await;
    h.limit("").await;
    h.b.tick_once().await;
    assert!(h.up());

    for mark in ["stopped_by_owner", "tripped"] {
        let h = stopped().await;
        h.sql(&format!("UPDATE proxied_copies SET {mark}=1"));
        h.limit("").await;
        h.b.tick_once().await;
        assert!(!h.up(), "{mark}");
    }
    // The owner's stop is the reason from then on.
    let h = stopped().await;
    h.b.stop_proxied_copy("sample", 1).await.unwrap();
    assert!(h.b.read(|db| db.load(1)).unwrap().1.no_counters.is_empty());
    let h = stopped().await;
    h.b.remove_proxied_copy("sample", 1).await.unwrap();
    assert!(h.b.read(|db| db.load(1)).unwrap().1.no_counters.is_empty());
    // A trip too.
    let h = stopped().await;
    let (held, _guard) = h.b.slugs.try_lock("sample").unwrap();
    h.b.mark(&held, 1, crate::db::Mark::Trip).unwrap();
    assert!(h.b.read(|db| db.load(1)).unwrap().1.no_counters.is_empty());
}

/// What is left of such a copy is stopped, and it is not started for that.
#[tokio::test(start_paused = true)]
async fn s45_a_copy_without_counters_is_repaired_as_one_that_is_down() {
    let h = deployed().await;
    h.passes("NNN").await;
    h.copy("sample", |c| {
        c.app_starts = true;
        c.needs = true
    });
    h.p.calls.lock().unwrap().clear();
    h.b.tick_once().await;
    assert_eq!(h.p.calls(), ["tick", "down 1 sample"]);
}

/// It is known early that a limit cannot be held, and said with each one.
#[tokio::test(start_paused = true)]
async fn s45_a_limit_that_cannot_be_held_is_said_at_once() {
    let h = fixture();
    let notices = || {
        let said = |e: &AppEvent| matches!(e, AppEvent::Notice { message, .. } if message.contains("cannot be held"));
        h.sink.events().iter().filter(|e| said(e)).count()
    };
    let ack = ["account_risk".to_owned()];
    h.b.save_proxy(0, &values()).await.unwrap();
    let r = h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
    assert!(!r.warning.contains("cannot be held") && notices() == 0);
    h.p.mute.store(true, SeqCst);
    let r = h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
    assert!(r.warning.contains("cannot be held"));
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert_eq!(notices(), 1);
    h.limit("5").await;
    assert_eq!(notices(), 2);
    h.limit("").await;
    let r = h.b.deploy_proxied_copy("sample", 1, &ack).await.unwrap();
    h.b.start_proxied_copy("sample", 1).await.unwrap();
    assert!(!r.warning.contains("cannot be held") && notices() == 2);
}

/// A computer on which the service was never deployed.
async fn undeployed() -> Harness {
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    h.sql("DELETE FROM deployments");
    h
}
impl Harness {
    fn route(&self) -> Option<i64> {
        self.b.app.route_of("sample").unwrap()
    }
    async fn routed(&self, id: i64) -> Result<ProxiedResult, String> {
        let form = [("EMAIL".to_owned(), "form".to_owned())].into();
        let ack = ["account_risk".to_owned()];
        self.b
            .deploy_service_routed("sample", id, &form, &ack)
            .await
    }
}

#[tokio::test(start_paused = true)]
async fn s46_a_service_runs_through_a_proxy_from_its_first_start() {
    let h = undeployed().await;
    let ack = ["account_risk".to_owned()];
    // A copy beside the service needs the service.
    assert!(h.b.deploy_proxied_copy("sample", 1, &ack).await.is_err());
    assert_eq!(h.routed(1).await.unwrap().exit_ip, "203.0.113.9");
    assert_eq!(h.route(), Some(1));
    assert_eq!(h.p.calls()[..2], ["routed form", "deploy"]);
    assert_eq!(h.b.read(|db| db.records(1)).unwrap().len(), 1);
    // One that runs directly is not taken over.
    let h = fixture();
    h.b.save_proxy(0, &values()).await.unwrap();
    assert!(h.routed(1).await.unwrap_err().contains("own IP"));
    assert_eq!((h.route(), h.p.calls()), (None, vec![]));
}

/// The route keeps the service from starting directly beside a copy that may run.
#[tokio::test(start_paused = true)]
async fn s46_a_route_goes_only_when_nothing_of_the_copy_exists() {
    for (what, stays) in [
        ("refused", false),
        ("failed", true),
        ("no answer", true),
        ("no own address", false),
        ("no such proxy", false),
    ] {
        for before in [None, Some(1), Some(2)] {
            let h = undeployed().await;
            let mut other = values();
            other.insert("host".into(), "other.net".into());
            h.b.save_proxy(0, &other).await.unwrap();
            if let Some(id) = before {
                h.sql(&format!("INSERT INTO routes VALUES('sample',{id},'')"));
            }
            match what {
                "refused" => {
                    h.p.fail.store(true, SeqCst);
                    h.p.not_created.store(true, SeqCst);
                }
                "failed" => h.p.fail.store(true, SeqCst),
                "no answer" => h.p.hang.store(true, SeqCst),
                "no own address" => h.p.no_own.store(true, SeqCst),
                _ => h.sql("DELETE FROM proxies WHERE id=1"),
            }
            let e = h.routed(1).await.unwrap_err();
            let want = if stays { Some(1) } else { before };
            assert_eq!(h.route(), want, "{what} {before:?}");
            let says = e.contains("stays set to run through this proxy");
            assert_eq!(says, stays && before != Some(1), "{what}: {e}");
            // Its record stays with it.
            let records = h.b.read(|db| db.records(1)).unwrap();
            assert_eq!(records.len(), usize::from(stays), "{what}");
            // The service is free again.
            assert!(h.b.slugs.try_lock("sample").is_ok());
        }
    }
}

/// From the check of the route until it is taken back nobody else has the service.
#[tokio::test(start_paused = true)]
async fn s46_the_service_is_held_over_the_whole_deploy() {
    let h = undeployed().await;
    h.p.fail.store(true, SeqCst);
    h.p.not_created.store(true, SeqCst);
    *h.p.own_takes.lock().unwrap() = Duration::from_secs(3);
    *h.p.deploy_takes.lock().unwrap() = Duration::from_secs(5);
    let held = h.b.slugs.try_lock("sample").unwrap();
    let (e, ()) = tokio::join!(h.routed(1), async {
        // Another change comes first. Nothing is recorded before that is over.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(h.route(), None);
        drop(held);
        for _ in 0..7 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(h.route(), Some(1));
            assert!(h.b.slugs.try_lock("sample").is_err());
        }
    });
    assert!(e.is_err());
    assert_eq!(h.route(), None);
}

#[tokio::test(start_paused = true)]
async fn s46_what_cannot_run_through_a_proxy_gets_no_route() {
    for what in ["manual", "custom", "ports", "tick", "retired", "gone"] {
        let mut h = undeployed().await;
        let mut s = service();
        match what {
            "manual" => s.raw["manual_only"] = json!(true),
            "custom" => s.custom = true,
            "ports" => s.docker.network_mode = "host".into(),
            "retired" => s.status = "dead".into(),
            "tick" => s.raw["requirements"]["proxy_risk"] = json!({}),
            _ => s.slug = "other".into(),
        }
        let services = ServiceManager::new(
            h.b.app.clone(),
            Arc::new(Catalog::load_entries([], None).unwrap()),
        );
        services.catalog_provider().set_custom(vec![s]);
        h.b = ProxyBindings::new(h.b.app.clone(), &services, Some(h.p.clone()));
        let form = Values::new();
        let ack: &[String] = if what == "tick" {
            &[]
        } else {
            &["account_risk".into()]
        };
        let done = h.b.deploy_service_routed("sample", 1, &form, ack);
        assert!(done.await.is_err(), "{what}");
        assert_eq!((h.route(), h.p.calls()), (None, vec![]), "{what}");
        // Nor is the user told to remove it here and then deploy it that way.
        h.sql("INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) VALUES('sample','','','','running','existing-docker','','')");
        let done = h.b.deploy_service_routed("sample", 1, &form, ack);
        assert!(!done.await.unwrap_err().contains("own IP"), "{what}");
    }
}
