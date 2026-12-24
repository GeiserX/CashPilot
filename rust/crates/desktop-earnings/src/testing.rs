//! A started earnings app on fake engines, for this crate's tests and the
//! wiring tests of other lanes.

use crate::{
    CredentialChecker, EarningsApp, EarningsDeps, Exchange, FakeCollectorRegistry,
    FakeEarningsCatalog, ManualClock, RateSource, RecordingEarningsEvents, ServiceMeta,
};
use cashpilot_desktop_app::{
    BoxFuture, DesktopApp, Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall,
    FakeKeychain, FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
    FakeUpstreamProvider, RecordingEventSink, StartupOptions,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// A rate source that is never asked: tests seed rates by hand.
pub struct NoRates;

impl RateSource for NoRates {
    fn get(&self, _url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async { Err("offline".to_owned()) })
    }
}

/// The parts of one started app a test reads.
pub struct Harness {
    pub earnings: Arc<EarningsApp>,
    pub desktop: Arc<DesktopApp>,
    pub sink: Arc<RecordingEventSink>,
    pub collectors: Arc<FakeCollectorRegistry>,
    pub events: Arc<RecordingEarningsEvents>,
    pub catalog: Arc<FakeEarningsCatalog>,
    pub clock: Arc<ManualClock>,
}

/// Go's test engines: every engine a fake.
pub fn fake_engines() -> Engines {
    Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    }
}

/// Start an app in `dir` with `services`, the clock at `now_ms`, and the
/// given crypto USD prices and USD-based fiat rates, fetched at `now_ms`.
pub fn started(
    dir: &Path,
    services: Vec<ServiceMeta>,
    now_ms: i64,
    crypto_usd: &[(&str, f64)],
    fiat: &[(&str, f64)],
) -> Harness {
    started_with_checker(dir, services, now_ms, crypto_usd, fiat, None)
}

/// [`started`] with a credential checker.
pub fn started_with_checker(
    dir: &Path,
    services: Vec<ServiceMeta>,
    now_ms: i64,
    crypto_usd: &[(&str, f64)],
    fiat: &[(&str, f64)],
    checker: Option<Arc<dyn CredentialChecker>>,
) -> Harness {
    let sink = Arc::new(RecordingEventSink::new());
    let desktop = Arc::new(DesktopApp::new(fake_engines(), Arc::clone(&sink) as Arc<_>));
    let mut opts = StartupOptions::new(dir);
    opts.os_locales = vec!["en-US".to_owned()];
    opts.hostname = "test-host".to_owned();
    let ended = services.iter().filter(|s| s.discontinued());
    opts.discontinued = ended.map(|s| s.slug.clone()).collect();
    desktop.startup(opts).expect("startup succeeds");
    let clock = Arc::new(ManualClock::new(now_ms));
    let exchange = Arc::new(Exchange::new(
        Arc::new(NoRates),
        Arc::clone(&clock) as Arc<_>,
    ));
    let own = |pairs: &[(&str, f64)]| -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    };
    let mut fiat_map = own(fiat);
    fiat_map.entry("USD".to_owned()).or_insert(1.0);
    exchange.set_rates(fiat_map, own(crypto_usd), Some(now_ms.div_euclid(1000)));
    let catalog = Arc::new(FakeEarningsCatalog::new(services));
    let collectors = Arc::new(FakeCollectorRegistry::default());
    let events = Arc::new(RecordingEarningsEvents::default());
    let earnings = EarningsApp::new(
        Arc::clone(&desktop),
        EarningsDeps {
            catalog: Arc::clone(&catalog) as Arc<_>,
            exchange,
            collectors: Arc::clone(&collectors) as Arc<_>,
            checker,
            clock: Arc::clone(&clock) as Arc<_>,
        },
    );
    earnings.set_events(Arc::clone(&events) as Arc<_>);
    Harness {
        earnings,
        desktop,
        sink,
        collectors,
        events,
        catalog,
        clock,
    }
}
